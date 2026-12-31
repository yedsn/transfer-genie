use super::*;
use image::ImageFormat;
use pulldown_cmark::{Event, Parser, Tag, TagEnd};
use rusqlite::{params, Connection, OptionalExtension};
use std::io::{Cursor, Write};
use uuid::Uuid;

const PREFIX: &str = "transfer-genie-attachment://";
const MAX_BYTES: usize = 32 * 1024 * 1024;

#[cfg(test)]
pub(crate) fn create_test_draft(state: &AppState) -> (String, serde_json::Value, Vec<u8>, Vec<u8>) {
    let context = active_context(state, None).unwrap();
    let scope = scope_key(&context);
    let a = Uuid::new_v4();
    let b = Uuid::new_v4();
    let bytes_for = |size| {
        let mut bytes = Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(size, 2)
            .write_to(&mut bytes, ImageFormat::Png)
            .unwrap();
        bytes.into_inner()
    };
    let first = bytes_for(2);
    let second = bytes_for(3);
    save_draft_image(
        state,
        &context,
        scope,
        a,
        "same.png",
        &first,
        "image/png",
        "png",
    )
    .unwrap();
    save_draft_image(
        state,
        &context,
        scope,
        b,
        "same.png",
        &second,
        "image/png",
        "png",
    )
    .unwrap();
    (
        format!("before\n\n![first]({PREFIX}{a})\n\nmiddle\n\n![second]({PREFIX}{b})"),
        serde_json::json!({"scope":scope}),
        first,
        second,
    )
}

use crate::history::InlineImage;

fn scope_key(context: &IntegrationTargetContext) -> Uuid {
    let space = match &context.provider {
        storage_provider::ProviderConfig::Supabase(profile) => profile
            .supabase
            .as_ref()
            .map(|value| value.space_id.as_str())
            .unwrap_or_default(),
        _ => "",
    };
    let identity = serde_json::json!([
        context.provider_kind(),
        context.profile_id(),
        context.owner_scope,
        space
    ]);
    Uuid::new_v5(&Uuid::NAMESPACE_URL, identity.to_string().as_bytes())
}

fn active_context(
    state: &AppState,
    expected: Option<Uuid>,
) -> Result<IntegrationTargetContext, String> {
    let context = resolve_send_target_context(state, &current_settings(state)?)?;
    if expected.is_some_and(|scope| scope != scope_key(&context)) {
        return Err("草稿属于另一个存储空间，请切回原空间".into());
    }
    Ok(context)
}

#[tauri::command]
pub(crate) fn inline_image_scope(state: State<'_, AppState>) -> Result<Uuid, String> {
    Ok(scope_key(&active_context(&state, None)?))
}

fn stored_path(
    state: &AppState,
    context: &IntegrationTargetContext,
    folder: &str,
    id: Uuid,
) -> PathBuf {
    endpoint_files_dir(state, context.profile_id())
        .join("inline-images")
        .join(scope_key(context).to_string())
        .join(folder)
        .join(id.to_string())
}

pub(crate) fn supabase_cached_image_path(
    state: &AppState,
    profile_id: &str,
    owner_scope: &str,
    attachment_id: &str,
) -> Option<PathBuf> {
    let id = Uuid::parse_str(attachment_id).ok()?;
    let profile =
        storage_provider::resolve_provider_by_id(&current_settings(state).ok()?, profile_id)
            .ok()?;
    let storage_provider::ProviderConfig::Supabase(_) = profile else {
        return None;
    };
    let context = IntegrationTargetContext {
        generation: None,
        provider: profile,
        owner_scope: owner_scope.into(),
        session: None,
    };
    Some(stored_path(state, &context, "message", id))
}

// Run once per launch, before any editor can hold an undo history or an in-flight import.
pub(crate) fn collect_unused_draft_images(state: &AppState) -> Result<(), String> {
    let conn = Connection::open(&state.db_path).map_err(stringify_error)?;
    let mut retained = HashSet::new();
    let mut retain =
        |text: &str| retained.extend(references(text).into_iter().map(|(_, id, _)| id));
    if let Some((_, snapshot)) =
        db::get_desktop_workspace(&state.db_path).map_err(stringify_error)?
    {
        let workspace: serde_json::Value =
            serde_json::from_str(&snapshot).map_err(stringify_error)?;
        let mut visit = |tab: &serde_json::Value| {
            if let Some(text) = tab["text"].as_str() {
                retain(text);
            }
        };
        if let Some(panes) = workspace["panes"].as_array() {
            for pane in panes {
                if let Some(tabs) = pane["tabs"].as_array() {
                    for tab in tabs {
                        visit(tab);
                    }
                }
            }
        }
        if let Some(detached) = workspace["detachedTabs"].as_array() {
            for entry in detached {
                visit(&entry["tab"]);
            }
        }
    }
    let mut statement = conn
        .prepare("SELECT payload_json FROM mobile_composer_drafts")
        .map_err(stringify_error)?;
    let rows = statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(stringify_error)?;
    for row in rows {
        let draft: serde_json::Value =
            serde_json::from_str(&row.map_err(stringify_error)?).map_err(stringify_error)?;
        if let Some(text) = draft["text"].as_str() {
            retain(text);
        }
    }
    let grace = Duration::from_secs(24 * 60 * 60);
    let Ok(endpoints) = fs::read_dir(&state.files_base_dir) else {
        return Ok(());
    };
    for endpoint in endpoints.flatten() {
        if !endpoint.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let Ok(scopes) = fs::read_dir(endpoint.path().join("inline-images")) else {
            continue;
        };
        for scope in scopes.flatten() {
            let Ok(scope_id) = Uuid::parse_str(&scope.file_name().to_string_lossy()) else {
                continue;
            };
            if !scope.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            let Ok(files) = fs::read_dir(scope.path().join("draft")) else {
                continue;
            };
            for file in files.flatten() {
                let name = file.file_name();
                let id = Uuid::parse_str(&name.to_string_lossy()).ok();
                if id.is_some_and(|id| retained.contains(&id)) {
                    continue;
                }
                if !file.file_type().is_ok_and(|kind| kind.is_file()) {
                    continue;
                }
                if !file
                    .metadata()
                    .and_then(|metadata| metadata.modified())
                    .ok()
                    .and_then(|mtime| mtime.elapsed().ok())
                    .is_some_and(|age| age >= grace)
                {
                    continue;
                }
                if fs::remove_file(file.path()).is_ok() {
                    if let Some(id) = id {
                        conn.execute(
                            "DELETE FROM draft_images WHERE scope=?1 AND image_id=?2",
                            params![scope_id.to_string(), id.to_string()],
                        )
                        .map_err(stringify_error)?;
                    }
                }
            }
        }
    }
    Ok(())
}

fn inspect_image(data: &[u8]) -> Result<(&'static str, &'static str), String> {
    if data.len() > MAX_BYTES {
        return Err("图片超过 32 MiB".into());
    }
    let format = image::guess_format(data).map_err(|_| "无法识别图片格式")?;
    let details = match format {
        ImageFormat::Png => ("image/png", "png"),
        ImageFormat::Jpeg => ("image/jpeg", "jpg"),
        ImageFormat::Gif => ("image/gif", "gif"),
        ImageFormat::WebP => ("image/webp", "webp"),
        ImageFormat::Bmp => ("image/bmp", "bmp"),
        _ => return Err("请选择 PNG、JPEG、GIF、WebP 或 BMP 图片".into()),
    };
    let mut reader = image::io::Reader::with_format(Cursor::new(data), format);
    let mut limits = image::io::Limits::default();
    limits.max_image_width = Some(16384);
    limits.max_image_height = Some(16384);
    limits.max_alloc = Some(256 * 1024 * 1024);
    reader.limits(limits);
    reader.decode().map_err(|_| "图片损坏或尺寸过大")?;
    Ok(details)
}

fn publish(path: &Path, data: &[u8]) -> Result<(), String> {
    fs::create_dir_all(path.parent().ok_or("图片目录无效")?).map_err(|e| e.to_string())?;
    let temporary = path.with_extension(Uuid::new_v4().to_string());
    let result = (|| {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        file.write_all(data)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result.map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) async fn import_inline_image(
    state: State<'_, AppState>,
    scope: Uuid,
    id: Uuid,
    name: String,
    path: Option<PathBuf>,
    data: Option<Vec<u8>>,
) -> Result<InlineImage, String> {
    let context = active_context(&state, Some(scope))?;
    let bytes = match (path, data) {
        (Some(path), None) => {
            let meta = fs::metadata(&path).map_err(|e| e.to_string())?;
            if !meta.is_file() || meta.len() > MAX_BYTES as u64 {
                return Err("请选择不超过 32 MiB 的图片".into());
            }
            fs::read(path).map_err(|e| e.to_string())?
        }
        (None, Some(data)) => data,
        _ => return Err("图片来源无效".into()),
    };
    let (mime, extension) = inspect_image(&bytes)?;
    save_draft_image(&state, &context, scope, id, &name, &bytes, mime, extension)
}

#[allow(clippy::too_many_arguments)]
fn save_draft_image(
    state: &AppState,
    context: &IntegrationTargetContext,
    scope: Uuid,
    id: Uuid,
    name: &str,
    bytes: &[u8],
    mime: &str,
    extension: &str,
) -> Result<InlineImage, String> {
    let image = InlineImage {
        id,
        name: sanitize_filename(name),
        mime: mime.into(),
        extension: extension.into(),
        size: bytes.len() as u64,
        digest: format!("{:x}", Sha256::digest(bytes)),
    };
    let original = stored_path(state, context, "draft", id);
    let mut conn = Connection::open(&state.db_path).map_err(|e| e.to_string())?;
    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    tx.execute(
        "INSERT INTO draft_images(scope,image_id,metadata) VALUES (?1,?2,?3)",
        params![
            scope.to_string(),
            id.to_string(),
            serde_json::to_string(&image).map_err(|e| e.to_string())?
        ],
    )
    .map_err(|e| e.to_string())?;
    active_context(state, Some(scope))?;
    publish(&original, bytes)?;
    if let Err(error) = tx.commit() {
        let _ = fs::remove_file(&original);
        return Err(error.to_string());
    }
    Ok(image)
}

pub(crate) fn references(text: &str) -> Vec<(std::ops::Range<usize>, Uuid, String)> {
    let mut result = Vec::new();
    let mut image = None;
    for (event, range) in
        Parser::new_ext(text, pulldown_cmark::Options::ENABLE_GFM).into_offset_iter()
    {
        match event {
            Event::Start(Tag::Image { dest_url, .. }) if image.is_none() => {
                if let Some(id) = dest_url
                    .strip_prefix(PREFIX)
                    .and_then(|s| Uuid::parse_str(s).ok())
                {
                    image = Some((range, id, String::new()));
                }
            }
            Event::Text(text) | Event::Code(text) => {
                if let Some((_, _, alt)) = &mut image {
                    alt.push_str(&text);
                }
            }
            Event::End(TagEnd::Image) => {
                if let Some(value) = image.take() {
                    result.push(value);
                }
            }
            _ => {}
        }
    }
    result
}

pub(crate) fn remap_references(text: &str, map: &HashMap<Uuid, Uuid>) -> String {
    let mut result = text.to_string();
    for (range, id, alt) in references(text).into_iter().rev() {
        if let Some(next) = map.get(&id) {
            let alt = alt
                .replace(char::from(92), "\\\\")
                .replace('[', "\\[")
                .replace(']', "\\]")
                .replace(['\r', '\n'], " ");
            result.replace_range(range, &format!("![{alt}]({PREFIX}{next})"));
        }
    }
    result
}

fn draft_image(state: &AppState, scope: Uuid, id: Uuid) -> Result<Option<InlineImage>, String> {
    let conn = Connection::open(&state.db_path).map_err(|e| e.to_string())?;
    let json: Option<String> = conn
        .query_row(
            "SELECT metadata FROM draft_images WHERE scope=?1 AND image_id=?2",
            params![scope.to_string(), id.to_string()],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    json.map(|json| serde_json::from_str(&json).map_err(|e| e.to_string()))
        .transpose()
}

#[derive(Serialize)]
pub(crate) struct ImagePreview {
    mime: String,
    data: String,
}

#[tauri::command]
pub(crate) async fn preview_inline_image(
    state: State<'_, AppState>,
    id: Uuid,
    scope: Uuid,
    filename: Option<String>,
) -> Result<ImagePreview, String> {
    let context = active_context(&state, Some(scope))?;
    let bytes = if let Some(filename) = filename {
        message_image(&state, &context, &filename, id).await?
    } else {
        let image = draft_image(&state, scope, id)?.ok_or("草稿图片不可用，请重新选择")?;
        read_verified(
            &stored_path(&state, &context, "draft", id),
            image.size,
            Some(&image.digest),
        )?
    };
    let (mime, _) = inspect_image(&bytes)?;
    active_context(&state, Some(scope))?;
    Ok(ImagePreview {
        mime: mime.into(),
        data: BASE64.encode(bytes),
    })
}

fn read_verified(path: &Path, size: u64, digest: Option<&str>) -> Result<Vec<u8>, String> {
    if size > MAX_BYTES as u64 {
        return Err("图片超过 32 MiB".into());
    }
    let data = fs::read(path).map_err(|_| "图片原件不可用")?;
    verify(&data, size, digest)?;
    Ok(data)
}

fn verify(bytes: &[u8], size: u64, digest: Option<&str>) -> Result<(), String> {
    if bytes.len() as u64 != size
        || digest.is_some_and(|digest| format!("{:x}", Sha256::digest(bytes)) != digest)
    {
        return Err("图片不完整或校验失败".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remaps_only_real_image_nodes_and_keeps_repeated_references() {
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        let message = Uuid::new_v4();
        let first = format!("![same.png]({PREFIX}{a})");
        let second = format!("![same.png]({PREFIX}{b})");
        let code = format!("`{first}`");
        let escaped = format!("\\{first}");
        let fenced = format!("```\n{second}\n```");
        let input = format!("{first}\n\n{second}\n\n{code}\n\n{escaped}\n\n{fenced}\n\n{first}");
        let mapping = image_mapping(&input, message);
        assert_eq!(mapping.len(), 2);
        assert_ne!(mapping[&a], mapping[&b]);
        assert_ne!(mapping[&a], image_mapping(&input, Uuid::new_v4())[&a]);
        let rewritten = remap_references(&input, &mapping);
        assert!(rewritten.contains(&code));
        assert!(rewritten.contains(&escaped));
        assert!(rewritten.contains(&fenced));
        assert_eq!(
            references(&rewritten)
                .into_iter()
                .map(|(_, id, _)| id)
                .collect::<Vec<_>>(),
            vec![mapping[&a], mapping[&b], mapping[&a]]
        );
    }

    #[test]
    fn validates_originals_and_publishes_complete_png() {
        let source = image::DynamicImage::new_rgb8(2, 3);
        let mut bytes = Cursor::new(Vec::new());
        source.write_to(&mut bytes, ImageFormat::Png).unwrap();
        let bytes = bytes.into_inner();
        assert_eq!(inspect_image(&bytes).unwrap(), ("image/png", "png"));
        assert!(inspect_image(&bytes[..12]).is_err());
        let root = std::env::temp_dir().join(Uuid::new_v4().to_string());
        let target = root.join("original");
        publish(&target, &bytes).unwrap();
        let digest = format!("{:x}", Sha256::digest(&bytes));
        assert_eq!(
            read_verified(&target, bytes.len() as u64, Some(&digest)).unwrap(),
            bytes
        );
        assert!(publish(&root, &bytes).is_err());
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        fs::remove_dir_all(root).unwrap();
    }
}

pub(crate) fn image_path(filename: &str, image: &InlineImage) -> Result<String, String> {
    if filename.contains(['/', char::from(92)])
        || parse_message_filename(filename).is_none()
        || !matches!(
            image.extension.as_str(),
            "png" | "jpg" | "webp" | "gif" | "bmp"
        )
    {
        return Err("图文附件路径无效".into());
    }
    Ok(format!(
        "files/.attachments/v1/{filename}/{}.{}",
        image.id, image.extension
    ))
}

fn stringify_error(error: impl std::fmt::Display) -> String {
    error.to_string()
}

pub(crate) fn webdav_entry(
    state: &AppState,
    endpoint_id: &str,
    filename: &str,
) -> Result<Option<(HistoryEntry, bool)>, String> {
    let conn = Connection::open(&state.db_path).map_err(stringify_error)?;
    let row: Option<(String, bool)> = conn
        .query_row(
            "SELECT entry,pending FROM webdav_inline_messages WHERE endpoint_id=?1 AND filename=?2",
            params![endpoint_id, filename],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(stringify_error)?;
    row.map(|(json, pending)| {
        serde_json::from_str(&json)
            .map(|entry| (entry, pending))
            .map_err(stringify_error)
    })
    .transpose()
}

pub(crate) fn record_webdav_images(
    state: &AppState,
    endpoint_id: &str,
    entry: &HistoryEntry,
) -> Result<(), String> {
    if entry.attachments.is_empty() {
        return Ok(());
    }
    for image in &entry.attachments {
        image_path(&entry.filename, image)?;
    }
    Connection::open(&state.db_path).map_err(stringify_error)?.execute(
        "INSERT INTO webdav_inline_messages(endpoint_id,filename,entry,pending) VALUES (?1,?2,?3,0)
         ON CONFLICT(endpoint_id,filename) DO UPDATE SET entry=excluded.entry WHERE pending=0",
        params![endpoint_id, entry.filename, serde_json::to_string(entry).map_err(stringify_error)?],
    ).map_err(stringify_error)?;
    Ok(())
}

pub(crate) fn pending_webdav_count(state: &AppState, endpoint_id: &str) -> Result<i64, String> {
    Connection::open(&state.db_path)
        .map_err(stringify_error)?
        .query_row(
            "SELECT count(*) FROM webdav_inline_messages WHERE endpoint_id=?1 AND pending<>0",
            [endpoint_id],
            |row| row.get(0),
        )
        .map_err(stringify_error)
}

pub(crate) async fn message_image(
    state: &AppState,
    context: &IntegrationTargetContext,
    filename: &str,
    id: Uuid,
) -> Result<Vec<u8>, String> {
    ensure_integration_context(state, context)?;
    let bytes = read_message_image(state, context, filename, id).await?;
    ensure_integration_context(state, context)?;
    Ok(bytes)
}

async fn read_message_image(
    state: &AppState,
    context: &IntegrationTargetContext,
    filename: &str,
    id: Uuid,
) -> Result<Vec<u8>, String> {
    let message = db::get_message_for_scope(
        &state.db_path,
        context.profile_id(),
        &context.owner_scope,
        filename,
    )
    .map_err(stringify_error)?
    .ok_or("图文消息不可用")?;
    if message.format != "markdown"
        || !references(message.content.as_deref().unwrap_or_default())
            .iter()
            .any(|(_, image_id, _)| *image_id == id)
    {
        return Err("该消息没有引用此图片".into());
    }
    let cache = stored_path(state, context, "message", id);
    let (bytes, size, digest) = match &context.provider {
        storage_provider::ProviderConfig::Webdav(endpoint) => {
            let (entry, _) = webdav_entry(state, &endpoint.id, filename)?.ok_or("图片尚未同步")?;
            let image = entry
                .attachments
                .iter()
                .find(|image| image.id == id)
                .ok_or("图片尚未同步")?;
            if let Ok(data) = read_verified(&cache, image.size, Some(&image.digest)) {
                return Ok(data);
            }
            if image.size > MAX_BYTES as u64 {
                return Err("图片超过 32 MiB".into());
            }
            let download =
                webdav::download_file_stream(&state.http, endpoint, &image_path(filename, image)?)
                    .await?;
            let data = bot_runtime::read_limited_stream(download.stream, MAX_BYTES).await?;
            (data, image.size, Some(image.digest.clone()))
        }
        storage_provider::ProviderConfig::Supabase(profile) => {
            let (message_id, _) = db::get_message_sync_identity(
                &state.db_path,
                &profile.id,
                &context.owner_scope,
                filename,
            )
            .map_err(stringify_error)?
            .ok_or("图文消息不可用")?;
            let image = db::get_attachment_sync_record(
                &state.db_path,
                &profile.id,
                &context.owner_scope,
                &id.to_string(),
            )
            .map_err(stringify_error)?
            .filter(|image| image.message_id == message_id)
            .ok_or("图片尚未同步")?;
            let size = u64::try_from(image.size).map_err(stringify_error)?;
            if let Some(path) = image.local_path.as_deref() {
                if let Ok(data) = read_verified(Path::new(path), size, image.sha256.as_deref()) {
                    return Ok(data);
                }
            }
            if let Ok(data) = read_verified(&cache, size, image.sha256.as_deref()) {
                return Ok(data);
            }
            if size > MAX_BYTES as u64 || image.upload_state != "uploaded" {
                return Err("图片尚未同步或超过 32 MiB".into());
            }
            let config = profile.supabase.as_ref().ok_or("存储空间未绑定")?;
            let session = valid_supabase_session(state, &profile.id, false)
                .await
                .map_err(|error| error.message)?
                .ok_or("请先登录")?;
            if session.user_id != context.owner_scope {
                return Err("来源账号已切换".into());
            }
            let path = image.object_path.as_deref().ok_or("图片尚未同步")?;
            let prefix = format!("{}/{}/{}/", session.user_id, config.space_id, id);
            if !path.starts_with(&prefix) {
                return Err("图文附件路径无效".into());
            }
            let download =
                supabase_sync::download_storage_object_stream(&state.http, config, &session, path)
                    .await?;
            let data = bot_runtime::read_limited_stream(download.stream, MAX_BYTES).await?;
            (data, size, image.sha256)
        }
    };
    verify(&bytes, size, digest.as_deref())?;
    inspect_image(&bytes)?;
    publish(&cache, &bytes)?;
    Ok(bytes)
}

pub(crate) fn transfer_context(
    state: &AppState,
    provider: &storage_provider::ProviderConfig,
    session: Option<&supabase_auth::SupabaseSession>,
) -> Result<IntegrationTargetContext, String> {
    let current =
        storage_provider::resolve_provider_by_id(&current_settings(state)?, provider.profile_id())?;
    let owner_scope = match (provider, current, session) {
        (
            storage_provider::ProviderConfig::Webdav(expected),
            storage_provider::ProviderConfig::Webdav(actual),
            None,
        ) if *expected == actual => String::new(),
        (
            storage_provider::ProviderConfig::Supabase(expected),
            storage_provider::ProviderConfig::Supabase(actual),
            Some(session),
        ) if *expected == actual
            && state
                .supabase_sessions
                .lock()
                .map_err(stringify_error)?
                .get(&expected.id)
                .is_some_and(|current| current.user_id == session.user_id) =>
        {
            session.user_id.clone()
        }
        _ => return Err("存储空间或登录账号已更改，请重新检查传输计划".into()),
    };
    Ok(IntegrationTargetContext {
        generation: None,
        provider: provider.clone(),
        owner_scope,
        session: session.cloned(),
    })
}

pub(crate) fn transferred_body(
    message: &Message,
    entity_id: &str,
) -> Option<(String, HashMap<Uuid, Uuid>)> {
    let body = message.content.as_deref()?;
    if message.format != "markdown" || message.kind != "text" || message.transcript_source.is_some()
    {
        return None;
    }
    let mapping = image_mapping(body, Uuid::parse_str(entity_id).ok()?);
    (!mapping.is_empty()).then(|| (remap_references(body, &mapping), mapping))
}

pub(crate) async fn transfer_images(
    state: &AppState,
    provider: &storage_provider::ProviderConfig,
    session: Option<&supabase_auth::SupabaseSession>,
    message: &Message,
    mapping: &HashMap<Uuid, Uuid>,
) -> Result<Vec<(InlineImage, Vec<u8>)>, String> {
    let source = transfer_context(state, provider, session)?;
    let mut seen = HashSet::new();
    let mut images = Vec::with_capacity(mapping.len());
    for (_, source_id, description) in references(message.content.as_deref().unwrap_or_default()) {
        if !seen.insert(source_id) {
            continue;
        }
        let bytes = read_message_image(state, &source, &message.filename, source_id).await?;
        let (mime, extension) = inspect_image(&bytes)?;
        images.push((
            InlineImage {
                id: mapping[&source_id],
                name: if description.is_empty() {
                    format!("image.{extension}")
                } else {
                    sanitize_filename(&description)
                },
                mime: mime.into(),
                extension: extension.into(),
                size: bytes.len() as u64,
                digest: format!("{:x}", Sha256::digest(&bytes)),
            },
            bytes,
        ));
    }
    transfer_context(state, provider, session)?;
    Ok(images)
}

pub(crate) fn stage_transferred_images(
    state: &AppState,
    target: &IntegrationTargetContext,
    images: Vec<(InlineImage, Vec<u8>)>,
) -> Result<Vec<InlineImage>, String> {
    images
        .into_iter()
        .map(|(image, bytes)| {
            let path = stored_path(state, target, "message", image.id);
            if read_verified(&path, image.size, Some(&image.digest)).is_err() {
                publish(&path, &bytes)?;
            }
            Ok(image)
        })
        .collect()
}

pub(crate) async fn flush_webdav_images(
    state: &AppState,
    endpoint: &WebDavEndpoint,
) -> Result<(), String> {
    let entries = {
        let conn = Connection::open(&state.db_path).map_err(stringify_error)?;
        let mut stmt = conn.prepare("SELECT entry,pending,tag_changes FROM webdav_inline_messages WHERE endpoint_id=?1 AND pending<>0 ORDER BY pending DESC,rowid").map_err(stringify_error)?;
        let rows = stmt
            .query_map([&endpoint.id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            })
            .map_err(stringify_error)?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(stringify_error)?
    };
    let context = IntegrationTargetContext {
        generation: None,
        provider: storage_provider::ProviderConfig::Webdav(endpoint.clone()),
        owner_scope: String::new(),
        session: None,
    };
    let mut first_error = None;
    for (json, pending, tag_changes) in entries {
        ensure_integration_context(state, &context)?;
        let result = async {
            let mut entry: HistoryEntry = serde_json::from_str(&json).map_err(stringify_error)?;
            if let Some(changes) = tag_changes {
                let (created, deleted): (Vec<MarkedTag>, Vec<String>) = serde_json::from_str(&changes).map_err(stringify_error)?;
                let loaded = history::load_history_with_layout(&state.http, endpoint).await?;
                let mut tags = loaded.tags;
                tags.retain(|tag| !deleted.contains(&tag.id));
                for tag in created {
                    if !tags.iter().any(|existing| existing.id == tag.id) { tags.push(tag); }
                }
                history::save_marked_tags(&state.http, endpoint, &tags).await?;
                let targets = loaded.entries.into_iter().filter(|entry| entry.marked_tag_ids.iter().any(|id| deleted.contains(id)))
                    .map(|entry| (entry.filename, entry.timestamp_ms)).collect::<Vec<_>>();
                let changed = history::mutate_history_entries_by_targets(&state.http, endpoint, &targets, |entry| {
                    let original = entry.marked_tag_ids.len();
                    entry.marked_tag_ids.retain(|id| !deleted.contains(id));
                    entry.marked_tag_ids.len() != original
                }).await?;
                invalidate_history_cache_for_paths(state, &endpoint.id, &changed.touched_paths)?;
                invalidate_history_cache_for_paths(state, &endpoint.id, &[history::HISTORY_TAGS_PATH.into()])?;
                Connection::open(&state.db_path).map_err(stringify_error)?.execute(
                    "UPDATE webdav_inline_messages SET tag_changes=NULL WHERE endpoint_id=?1 AND filename=?2", params![endpoint.id, entry.filename],
                ).map_err(stringify_error)?;
            }
            if pending == 2 {
                return delete_webdav_assets(state, endpoint, &entry).await;
            }
            let Some(message) =
                db::get_message_for_scope(&state.db_path, &endpoint.id, "", &entry.filename)
                    .map_err(stringify_error)?
            else {
                return Err("待发送图文消息的本地正文缺失".into());
            };
            for image in &entry.attachments {
                let bytes = read_verified(
                    &stored_path(state, &context, "message", image.id),
                    image.size,
                    Some(&image.digest),
                )?;
                webdav::upload_file_ensuring_parent(
                    &state.http,
                    endpoint,
                    &image_path(&entry.filename, image)?,
                    bytes,
                )
                .await?;
            }
            let path = message_remote_path(&entry.filename, entry.timestamp_ms);
            webdav::upload_file_ensuring_parent(
                &state.http,
                endpoint,
                &path,
                message.content.unwrap_or_default().into_bytes(),
            )
            .await?;
            entry.marked = message.marked;
            entry.marked_tag_ids = message.marked_tag_ids;
            entry.marked_due_date = message.marked_due_date;
            entry.marked_pinned = message.marked_pinned;
            let changed =
                history::upsert_history_entries(&state.http, endpoint, vec![entry.clone()]).await?;
            invalidate_history_cache_for_paths(state, &endpoint.id, &changed.touched_paths)?;
            Connection::open(&state.db_path).map_err(stringify_error)?.execute(
                "UPDATE webdav_inline_messages SET pending=0,entry=?3 WHERE endpoint_id=?1 AND filename=?2",
                params![endpoint.id, entry.filename, serde_json::to_string(&entry).map_err(stringify_error)?],
            ).map_err(stringify_error)?;
            Connection::open(&state.db_path).map_err(stringify_error)?.execute(
                "UPDATE messages SET sync_state='synced' WHERE endpoint_id=?1 AND owner_scope='' AND filename=?2", params![endpoint.id, entry.filename],
            ).map_err(stringify_error)?;
            Ok(())
        }.await;
        if let Err(error) = result {
            first_error.get_or_insert(error);
        }
    }
    first_error.map_or(Ok(()), Err)
}

async fn delete_webdav_assets(
    state: &AppState,
    endpoint: &WebDavEndpoint,
    entry: &HistoryEntry,
) -> Result<(), String> {
    let path = message_remote_path(&entry.filename, entry.timestamp_ms);
    webdav::delete_file(&state.http, endpoint, &path, true).await?;
    let result = history::remove_history_entry_targets(
        &state.http,
        endpoint,
        &[(entry.filename.clone(), entry.timestamp_ms)],
    )
    .await?;
    invalidate_history_cache_for_paths(state, &endpoint.id, &result.touched_paths)?;
    for image in &entry.attachments {
        webdav::delete_file(
            &state.http,
            endpoint,
            &image_path(&entry.filename, image)?,
            true,
        )
        .await?;
    }
    Connection::open(&state.db_path)
        .map_err(stringify_error)?
        .execute(
            "DELETE FROM webdav_inline_messages WHERE endpoint_id=?1 AND filename=?2 AND pending=2",
            params![endpoint.id, entry.filename],
        )
        .map_err(stringify_error)?;
    Ok(())
}

pub(crate) fn delete_webdav_message(
    state: &AppState,
    endpoint: &WebDavEndpoint,
    filename: &str,
    remote: bool,
) -> Result<bool, String> {
    let Some((entry, pending)) = webdav_entry(state, &endpoint.id, filename)? else {
        return Ok(false);
    };
    let context = IntegrationTargetContext {
        generation: None,
        provider: storage_provider::ProviderConfig::Webdav(endpoint.clone()),
        owner_scope: String::new(),
        session: None,
    };
    if remote {
        let mut conn = Connection::open(&state.db_path).map_err(stringify_error)?;
        let tx = conn.transaction().map_err(stringify_error)?;
        tx.execute(
            "UPDATE webdav_inline_messages SET pending=2 WHERE endpoint_id=?1 AND filename=?2",
            params![endpoint.id, filename],
        )
        .map_err(stringify_error)?;
        tx.execute("DELETE FROM bot_records WHERE endpoint_id=?1 AND owner_scope='' AND pending=1 AND json_extract(payload, '$.filename')=?2", params![endpoint.id, filename]).map_err(stringify_error)?;
        tx.execute(
            "DELETE FROM messages WHERE endpoint_id=?1 AND owner_scope='' AND filename=?2",
            params![endpoint.id, filename],
        )
        .map_err(stringify_error)?;
        tx.commit().map_err(stringify_error)?;
        signal_sync_loop_reset(state);
    }
    if remote || !pending {
        for image in &entry.attachments {
            let _ = fs::remove_file(stored_path(state, &context, "message", image.id));
        }
    }
    Ok(true)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InlineSend {
    scope: Uuid,
    #[serde(default)]
    source_message: Option<String>,
}

pub(crate) fn check_scope(
    context: &IntegrationTargetContext,
    input: &InlineSend,
) -> Result<(), String> {
    if scope_key(context) == input.scope {
        Ok(())
    } else {
        Err("草稿属于另一个存储空间，请切回原空间".into())
    }
}

pub(crate) fn image_mapping(text: &str, message_id: Uuid) -> HashMap<Uuid, Uuid> {
    references(text)
        .into_iter()
        .map(|(_, id, _)| (id, Uuid::new_v5(&message_id, id.as_bytes())))
        .collect()
}

pub(crate) async fn prepare_send(
    state: &AppState,
    context: &IntegrationTargetContext,
    text: &str,
    message_id: Uuid,
    input: &InlineSend,
) -> Result<(String, Vec<InlineImage>), String> {
    check_scope(context, input)?;
    let mapping = image_mapping(text, message_id);
    if mapping.is_empty() {
        return Err("找不到有效的内嵌图片".into());
    }
    let mut images = Vec::with_capacity(mapping.len());
    let mut seen = HashSet::new();
    for (_, id, description) in references(text) {
        if !seen.insert(id) {
            continue;
        }
        let (mut image, bytes) = if let Some(image) = draft_image(state, input.scope, id)? {
            let bytes = read_verified(
                &stored_path(state, context, "draft", id),
                image.size,
                Some(&image.digest),
            )?;
            (image, bytes)
        } else if let Some(filename) = input.source_message.as_deref() {
            let bytes = message_image(state, context, filename, id).await?;
            let (mime, extension) = inspect_image(&bytes)?;
            let name = if description.is_empty() {
                format!("image.{extension}")
            } else {
                sanitize_filename(&description)
            };
            (
                InlineImage {
                    id,
                    name,
                    mime: mime.into(),
                    extension: extension.into(),
                    size: bytes.len() as u64,
                    digest: format!("{:x}", Sha256::digest(&bytes)),
                },
                bytes,
            )
        } else {
            return Err(format!("图片不可用，请重新插入：{description}"));
        };
        image.id = mapping[&id];
        let original = stored_path(state, context, "message", image.id);
        if read_verified(&original, image.size, Some(&image.digest)).is_err() {
            publish(&original, &bytes)?;
        }
        images.push(image);
    }
    ensure_integration_context(state, context)?;
    Ok((remap_references(text, &mapping), images))
}

pub(crate) fn enqueue_supabase_images(
    tx: &Connection,
    state: &AppState,
    context: &IntegrationTargetContext,
    profile: &StorageProfile,
    parent: &db::NewOutboxOperation,
    images: &[InlineImage],
) -> Result<(), String> {
    let config = profile.supabase.as_ref().ok_or("存储空间未绑定")?;
    for image in images {
        let id = image.id.to_string();
        let object = supabase_attachment_object_path(
            &context.owner_scope,
            &config.space_id,
            &id,
            &format!("image.{}", image.extension),
        );
        let path = stored_path(state, context, "message", image.id);
        let revision: i64 = tx.query_row(
            "SELECT remote_revision FROM attachment_sync WHERE endpoint_id=?1 AND owner_scope=?2 AND attachment_id=?3",
            params![profile.id, context.owner_scope, id], |row| row.get(0),
        ).optional().map_err(stringify_error)?.unwrap_or_default();
        tx.execute("INSERT INTO attachment_sync(endpoint_id,owner_scope,attachment_id,message_id,original_name,local_path,object_path,mime_type,size,sha256,upload_state,updated_at_ms) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,'local',?11)
            ON CONFLICT(endpoint_id,owner_scope,attachment_id) DO UPDATE SET original_name=excluded.original_name,local_path=excluded.local_path,
            object_path=excluded.object_path,mime_type=excluded.mime_type,size=excluded.size,sha256=excluded.sha256,upload_state='local',deleted_at_ms=NULL,updated_at_ms=excluded.updated_at_ms",
            params![profile.id, context.owner_scope, id, parent.entity_id, image.name, path.to_string_lossy(), object, image.mime, image.size, image.digest, parent.created_at_ms]).map_err(stringify_error)?;
        let operation = outbox_operation_with_id(
            &Uuid::new_v5(&image.id, parent.operation_id.as_bytes()).to_string(),
            &profile.id,
            &context.owner_scope,
            "attachment",
            &id,
            "upsert",
            revision,
            serde_json::json!({"messageId":parent.entity_id,"originalName":image.name,"objectPath":object,"mimeType":image.mime,"size":image.size,"sha256":image.digest}),
        )?;
        db::enqueue_outbox_with_dependency(tx, &operation, Some(&parent.operation_id))
            .map_err(stringify_error)?;
    }
    Ok(())
}

pub(crate) fn enqueue_webdav_images(
    tx: &Connection,
    message: &DbMessage,
    images: Vec<InlineImage>,
) -> Result<(), String> {
    let mut entry = message_to_history(message);
    entry.attachments = images;
    tx.execute("INSERT INTO webdav_inline_messages(endpoint_id,filename,entry,pending) VALUES (?1,?2,?3,1)", params![message.endpoint_id, message.filename, serde_json::to_string(&entry).map_err(stringify_error)?]).map_err(stringify_error)?;
    Ok(())
}

pub(crate) async fn send(
    state: &AppState,
    text: String,
    client_id: Option<String>,
    marked: Option<SendMarkedOptionsInput>,
    input: InlineSend,
) -> Result<SendMessageResult, String> {
    let _guard = state.sync_guard.lock().await;
    let settings = current_settings(state)?;
    let context = resolve_send_target_context(state, &settings)?;
    check_scope(&context, &input)?;
    let client_id = client_id
        .filter(|id| !id.trim().is_empty())
        .ok_or("缺少图文发送标识")?;
    let id = Uuid::new_v5(&input.scope, client_id.as_bytes());
    let message_id = id.to_string();
    if let Some((existing, _)) = db::get_message_by_id_for_scope(
        &state.db_path,
        context.profile_id(),
        &context.owner_scope,
        &message_id,
    )
    .map_err(stringify_error)?
    {
        if existing.format == "markdown"
            && existing.content.as_deref()
                == Some(&remap_references(&text, &image_mapping(&text, id)))
        {
            return Ok(supabase_send_result(context.profile_id(), &existing));
        }
        return Err("消息内容已变化，请重新发送".into());
    }
    let (body, images) = prepare_send(state, &context, &text, id, &input).await?;
    let timestamp_ms = now_ms();
    let filename = build_message_filename(&settings.sender_name, "message.md", timestamp_ms);
    let mut message = DbMessage {
        endpoint_id: context.profile_id().to_string(),
        filename: filename.clone(),
        sender: settings.sender_name,
        timestamp_ms,
        size: body.len() as i64,
        kind: "text".into(),
        original_name: "message.md".into(),
        etag: None,
        mtime: None,
        content: Some(body),
        local_path: None,
        remote_path: None,
        file_hash: None,
        marked: false,
        marked_tag_ids: Vec::new(),
        marked_pinned: false,
        marked_due_date: None,
        format: "markdown".into(),
        transcript_source: None,
        source_audio_mime_type: None,
        transcript_raw_text: None,
        source_kind: None,
        source_channel_id: None,
        source_message_id: None,
    };
    let mut conn = Connection::open(&state.db_path).map_err(stringify_error)?;
    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(stringify_error)?;
    match &context.provider {
        storage_provider::ProviderConfig::Supabase(profile) => {
            let session = context.session.as_ref().ok_or("请先登录")?;
            let changes = apply_supabase_send_marked_options(
                state,
                profile,
                session,
                &mut message,
                marked.unwrap_or_default(),
            )?;
            let op = outbox_operation_with_id(
                &Uuid::new_v5(&id, b"inline-message").to_string(),
                &profile.id,
                &context.owner_scope,
                "message",
                &message_id,
                "upsert",
                0,
                supabase_message_payload(&message),
            )?;
            db::save_message_with_marked_changes_in_transaction(
                &tx,
                &message,
                &changes.created_tags,
                &changes.cleaned_messages,
                &op,
                &changes.deleted_tags,
                None,
            )
            .map_err(stringify_error)?;
            enqueue_supabase_images(&tx, state, &context, profile, &op, &images)?;
        }
        storage_provider::ProviderConfig::Webdav(endpoint) => {
            message.remote_path = Some(message_remote_path(&filename, timestamp_ms));
            let tags =
                db::list_marked_tags(&state.db_path, &endpoint.id).map_err(stringify_error)?;
            let existing_ids: HashSet<_> = tags.iter().map(|tag| tag.id.clone()).collect();
            let (applied, deleted) =
                prepare_webdav_send_marked_options(tags, marked.unwrap_or_default())?;
            message.marked = applied.marked;
            message.marked_due_date = applied.due_date;
            message.marked_tag_ids = applied.tag_ids;
            db::upsert_message_in(&tx, &message).map_err(stringify_error)?;
            tx.execute("UPDATE messages SET message_id=?3,sync_state='pending' WHERE endpoint_id=?1 AND owner_scope='' AND filename=?2", params![endpoint.id, filename, message_id]).map_err(stringify_error)?;
            enqueue_webdav_images(&tx, &message, images)?;
            if applied.tags_changed {
                db::replace_marked_tags_in(&tx, &endpoint.id, &applied.tags)
                    .map_err(stringify_error)?;
                let created = applied
                    .tags
                    .into_iter()
                    .filter(|tag| !existing_ids.contains(&tag.id))
                    .collect::<Vec<_>>();
                tx.execute("UPDATE webdav_inline_messages SET tag_changes=?3 WHERE endpoint_id=?1 AND filename=?2",
                    params![endpoint.id, filename, serde_json::to_string(&(created, deleted)).map_err(stringify_error)?],
                ).map_err(stringify_error)?;
            }
        }
    }
    tx.commit().map_err(stringify_error)?;
    if context.session.is_some() {
        notify_supabase_outbox_pending(state);
    } else {
        signal_sync_loop_reset(state);
    }
    Ok(supabase_send_result(context.profile_id(), &message))
}
