//! Public shared skins for offline and online accounts.
//!
//! The launcher uploads the PNG to a public image host, records a CustomSkinLoader
//! `ElyByAPI` profile for the username in a public JSON registry, and prepends the
//! registry shards to `CustomSkinLoader.json` inside the selected game directories.
//! Other OneClient players with the shared source enabled resolve the same username
//! through CustomSkinLoader, so the skin is visible in game rather than only here.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use oneclient_cluster::Cluster;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

pub const CUSTOM_SKIN_LOADER_PROJECT_ID: &str = "idMHQ4n2";
pub const CUSTOM_SKIN_LOADER_NAME: &str = "CustomSkinLoader";

/// Free-tier namespaces hold 100 entries each. Sharding by username keeps the
/// registry usable past one namespace while every client resolves the same way.
const MANTLE_BASE: &str = "https://mantledb.sh/v2";
const SKIN_NAMESPACES: [&str; 8] = [
    "oneclient-skins-v1-a7c3e91b-0",
    "oneclient-skins-v1-a7c3e91b-1",
    "oneclient-skins-v1-a7c3e91b-2",
    "oneclient-skins-v1-a7c3e91b-3",
    "oneclient-skins-v1-a7c3e91b-4",
    "oneclient-skins-v1-a7c3e91b-5",
    "oneclient-skins-v1-a7c3e91b-6",
    "oneclient-skins-v1-a7c3e91b-7",
];
const MANTLE_ENTRY_PREFIX: &str = "oneclient-skins-v1-a7c3e91b-";
const OUR_ENTRY_PREFIX: &str = "OneClientSkins";
/// Fallback source so real (premium) players keep their Mojang skins. Only added
/// when nothing else is left in the load list, never over a user's own setup.
const MOJANG_ENTRY_NAME: &str = "Mojang";
const IMAGE_UPLOAD_URL: &str = "https://pomf2.lain.la/upload.php";
const IMAGE_HOST_PREFIX: &str = "https://pomf2.lain.la/f/";
const CSL_FOLDER: &str = "CustomSkinLoader";
const CSL_CONFIG: &str = "CustomSkinLoader.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalSkin {
    pub username: String,
    pub url: String,
    pub slim: bool,
    pub updated_at: String,
}

/// CustomSkinLoader's `ElyByAPI` loader expects `root + username`, so the root
/// ends in `/` and the entry is stored at `<shard>/skins/<username>`.
#[must_use]
pub fn shard_root(shard: usize) -> String {
    format!("{MANTLE_BASE}/{}/skins/", SKIN_NAMESPACES[shard])
}

#[must_use]
pub fn shard_for(username: &str) -> usize {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in username.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    (hash % SKIN_NAMESPACES.len() as u64) as usize
}

#[must_use]
pub fn source_entries() -> Vec<Value> {
    (0..SKIN_NAMESPACES.len())
        .map(|shard| {
            json!({
                "name": format!("{OUR_ENTRY_PREFIX}{shard}"),
                "type": "ElyByAPI",
                "root": shard_root(shard),
            })
        })
        .collect()
}

/// CustomSkinLoader's own default entry for official Minecraft skins, looked up by username.
#[must_use]
pub fn mojang_entry() -> Value {
    json!({ "name": MOJANG_ENTRY_NAME, "type": "MojangAPI" })
}

#[must_use]
pub fn public_record(image_url: &str, slim: bool) -> Value {
    let mut skin = json!({ "url": image_url });
    if slim {
        skin["metadata"] = json!({ "model": "slim" });
    }
    json!({ "SKIN": skin })
}

#[must_use]
pub fn valid_registry_username(username: &str) -> bool {
    (1..=16).contains(&username.len())
        && username
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn is_our_entry(entry: &Value) -> bool {
    entry
        .get("name")
        .and_then(Value::as_str)
        .is_some_and(|name| name.starts_with(OUR_ENTRY_PREFIX))
        || entry
            .get("root")
            .and_then(Value::as_str)
            .is_some_and(|root| root.starts_with(&format!("{MANTLE_BASE}/{MANTLE_ENTRY_PREFIX}")))
}

fn merge_config(existing: Option<&str>, enabled: bool) -> Result<String, String> {
    let mut root = match existing.map(str::trim).filter(|text| !text.is_empty()) {
        Some(text) => serde_json::from_str::<Value>(text)
            .map_err(|err| format!("CustomSkinLoader.json is not valid JSON: {err}"))?,
        None => json!({}),
    };
    let object = root
        .as_object_mut()
        .ok_or_else(|| "CustomSkinLoader.json is not a JSON object".to_string())?;

    let mut loadlist: Vec<Value> = object
        .get("loadlist")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    loadlist.retain(|entry| !is_our_entry(entry));

    // The config is often created by us before CustomSkinLoader ever runs, or
    // rebuilt after a parse error, and CustomSkinLoader does not add its defaults
    // to an existing file. With only the shared registry in the list, players
    // that are not in it (everyone on a real account) stay Steve/Alex. Keep a
    // Mojang lookup behind our entries whenever the user has no sources of their own.
    if loadlist.is_empty() {
        loadlist.push(mojang_entry());
    }

    if enabled {
        let mut merged = source_entries();
        merged.append(&mut loadlist);
        loadlist = merged;
    }

    object.insert("loadlist".to_string(), Value::Array(loadlist));
    let mut rendered = serde_json::to_string_pretty(&root)
        .map_err(|err| format!("Could not write CustomSkinLoader config: {err}"))?;
    rendered.push('\n');
    Ok(rendered)
}

#[must_use]
pub fn csl_config_path(game_dir: &Path) -> PathBuf {
    game_dir.join(CSL_FOLDER).join(CSL_CONFIG)
}

pub fn enable_source_for_game_dir(game_dir: &Path) -> Result<(), String> {
    let config_dir = game_dir.join(CSL_FOLDER);
    std::fs::create_dir_all(&config_dir).map_err(|err| {
        format!(
            "Could not create {}: {err}",
            config_dir.display()
        )
    })?;
    let path = config_dir.join(CSL_CONFIG);
    let existing = std::fs::read_to_string(&path).ok();
    let rendered = match merge_config(existing.as_deref(), true) {
        Ok(rendered) => rendered,
        Err(err) => {
            let backup = config_dir.join(format!("{CSL_CONFIG}.bak"));
            if path.is_file() {
                let _ = std::fs::copy(&path, &backup);
            }
            tracing::warn!(%err, path = %path.display(), "replacing unreadable CustomSkinLoader config");
            merge_config(None, true)?
        }
    };
    std::fs::write(&path, rendered)
        .map_err(|err| format!("Could not write {}: {err}", path.display()))?;
    // Drop CustomSkinLoader's cached profiles/textures so a republished skin
    // shows up on the next launch instead of waiting for cache expiry.
    let _ = std::fs::remove_dir_all(config_dir.join("cache"));
    Ok(())
}

pub fn disable_source_for_game_dir(game_dir: &Path) -> Result<(), String> {
    let path = csl_config_path(game_dir);
    let Ok(existing) = std::fs::read_to_string(&path) else {
        return Ok(());
    };
    let rendered = merge_config(Some(&existing), false)?;
    std::fs::write(&path, rendered)
        .map_err(|err| format!("Could not write {}: {err}", path.display()))
}

#[must_use]
pub fn source_enabled(game_dir: &Path) -> bool {
    std::fs::read_to_string(csl_config_path(game_dir))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| value.get("loadlist").and_then(Value::as_array).cloned())
        .is_some_and(|entries| entries.iter().any(is_our_entry))
}

#[must_use]
pub fn has_custom_skin_loader(game_dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(game_dir.join("mods")) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        name.ends_with(".jar") && name.contains("customskinloader")
    })
}

/// One representative cluster per unique modded game directory, preserving order.
#[must_use]
pub fn unique_modded_dirs(clusters: &[Cluster]) -> Vec<(PathBuf, i64)> {
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    for cluster in clusters {
        if !cluster.mc_loader.is_modded() {
            continue;
        }
        let Ok(dir) = cluster.game_dir() else {
            continue;
        };
        if seen.insert(dir.clone()) {
            result.push((dir, cluster.id));
        }
    }
    result
}

#[must_use]
pub fn local_dir() -> Option<PathBuf> {
    oneclient_common::paths::skins_dir().ok()
}

#[must_use]
pub fn local_png_path(account_id: Uuid) -> Option<PathBuf> {
    Some(local_dir()?.join(format!("{account_id}.png")))
}

#[must_use]
pub fn local_meta_path(account_id: Uuid) -> Option<PathBuf> {
    Some(local_dir()?.join(format!("{account_id}.json")))
}

#[must_use]
pub fn load_local_meta(account_id: Uuid) -> Option<LocalSkin> {
    let text = std::fs::read_to_string(local_meta_path(account_id)?).ok()?;
    serde_json::from_str(&text).ok()
}

#[must_use]
pub fn load_local_skin(account_id: Uuid) -> Option<(Vec<u8>, LocalSkin)> {
    let meta = load_local_meta(account_id)?;
    let bytes = std::fs::read(local_png_path(account_id)?).ok()?;
    Some((bytes, meta))
}

fn save_local_skin(account_id: Uuid, png: &[u8], meta: &LocalSkin) -> Result<(), String> {
    let dir = local_dir().ok_or_else(|| "Could not resolve the OneClient data folder".to_string())?;
    std::fs::create_dir_all(&dir)
        .map_err(|err| format!("Could not create {}: {err}", dir.display()))?;
    let png_path = dir.join(format!("{account_id}.png"));
    let meta_path = dir.join(format!("{account_id}.json"));
    std::fs::write(&png_path, png)
        .map_err(|err| format!("Could not save {}: {err}", png_path.display()))?;
    let meta_text = serde_json::to_string_pretty(meta)
        .map_err(|err| format!("Could not encode local skin metadata: {err}"))?;
    std::fs::write(&meta_path, meta_text)
        .map_err(|err| format!("Could not save {}: {err}", meta_path.display()))
}

/// Validates a Minecraft skin texture before uploading or previewing it.
pub fn validate_skin_png(bytes: &[u8]) -> Result<(), String> {
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err("the file is not a PNG image".to_string());
    }
    let image = image::load_from_memory(bytes).map_err(|err| format!("invalid PNG image: {err}"))?;
    let (width, height) = (image.width(), image.height());
    if width != 64 || !(height == 64 || height == 32) {
        return Err(format!(
            "skin must be 64x64 or 64x32 pixels, this one is {width}x{height}"
        ));
    }
    Ok(())
}

fn http_client() -> Result<reqwest::Client, String> {
    oneclient_net::install_crypto_provider();
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(45))
        .user_agent(format!("OneClient/{} shared-skins", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|err| format!("could not start HTTP client: {err}"))
}

async fn upload_png(client: &reqwest::Client, username: &str, png: &[u8]) -> Result<String, String> {
    let part = reqwest::multipart::Part::bytes(png.to_vec())
        .file_name(format!("{username}.png"))
        .mime_str("image/png")
        .map_err(|err| format!("could not prepare image upload: {err}"))?;
    let form = reqwest::multipart::Form::new().part("files[]", part);
    let response = client
        .post(IMAGE_UPLOAD_URL)
        .multipart(form)
        .send()
        .await
        .map_err(|err| format!("could not upload skin image: {err}"))?;
    let status = response.status();
    let text = response
        .text()
        .await
        .map_err(|err| format!("could not read image host response: {err}"))?;
    if !status.is_success() {
        return Err(format!("image host returned {status}: {}", text.chars().take(180).collect::<String>()));
    }
    let parsed: Value = serde_json::from_str(&text)
        .map_err(|err| format!("image host returned unexpected data: {err}"))?;
    let url = parsed
        .get("files")
        .and_then(Value::as_array)
        .and_then(|files| files.first())
        .and_then(|file| file.get("url"))
        .and_then(Value::as_str)
        .ok_or_else(|| "image host did not return a file URL".to_string())?;
    if !url.starts_with(IMAGE_HOST_PREFIX) {
        return Err(format!("image host returned an unexpected URL: {url}"));
    }
    Ok(url.to_string())
}

async fn write_public_profile(
    client: &reqwest::Client,
    username: &str,
    image_url: &str,
    slim: bool,
) -> Result<String, String> {
    let shard = shard_for(username);
    let entry_url = format!("{}{}", shard_root(shard), username);
    let body = public_record(image_url, slim);
    let response = client
        .post(&entry_url)
        .json(&body)
        .send()
        .await
        .map_err(|err| format!("could not reach the public skin registry: {err}"))?;
    let status = response.status();
    let text = response
        .text()
        .await
        .map_err(|err| format!("could not read skin registry response: {err}"))?;
    if !status.is_success() {
        return Err(format!(
            "public skin registry returned {status}: {}",
            text.chars().take(180).collect::<String>()
        ));
    }
    Ok(entry_url)
}

/// Uploads the PNG, publishes the username profile to the public registry and
/// stores a local copy for the launcher's preview.
pub async fn publish_skin(
    account_id: Uuid,
    username: &str,
    png: &[u8],
    slim: bool,
) -> Result<LocalSkin, String> {
    if !valid_registry_username(username) {
        return Err("username must be 1-16 letters, digits or underscores".to_string());
    }
    validate_skin_png(png)?;
    let client = http_client()?;
    let image_url = upload_png(&client, username, png).await?;
    write_public_profile(&client, username, &image_url, slim).await?;

    let meta = LocalSkin {
        username: username.to_string(),
        url: image_url,
        slim,
        updated_at: chrono::Utc::now().to_rfc3339(),
    };
    save_local_skin(account_id, png, &meta)?;
    Ok(meta)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_are_prepended_and_existing_sources_survive() {
        let existing = r#"{
            "loadlist": [
                {"name": "TLauncher", "type": "ElyByAPI", "root": "https://auth.tlauncher.org/skin/profile/texture/login/"},
                {"name": "LocalSkin", "type": "Legacy", "skin": "LocalSkin/skins/{USERNAME}.png"}
            ],
            "enableCape": true
        }"#;
        let merged = merge_config(Some(existing), true).unwrap();
        let parsed: Value = serde_json::from_str(&merged).unwrap();
        let list = parsed["loadlist"].as_array().unwrap();
        assert_eq!(list.len(), 2 + SKIN_NAMESPACES.len());
        assert!(list[0]["name"].as_str().unwrap().starts_with(OUR_ENTRY_PREFIX));
        assert_eq!(list[list.len() - 2]["name"], "TLauncher");
        assert_eq!(list[list.len() - 1]["name"], "LocalSkin");
        assert_eq!(parsed["enableCape"], true);

        let merged_again = merge_config(Some(&merged), true).unwrap();
        let parsed_again: Value = serde_json::from_str(&merged_again).unwrap();
        assert_eq!(
            parsed_again["loadlist"].as_array().unwrap().len(),
            list.len()
        );
    }

    #[test]
    fn fresh_config_keeps_mojang_fallback_after_our_entries() {
        for existing in [None, Some(""), Some(r#"{"loadlist": []}"#)] {
            let merged = merge_config(existing, true).unwrap();
            let parsed: Value = serde_json::from_str(&merged).unwrap();
            let list = parsed["loadlist"].as_array().unwrap();
            assert_eq!(list.len(), SKIN_NAMESPACES.len() + 1);
            assert!(list[0]["name"].as_str().unwrap().starts_with(OUR_ENTRY_PREFIX));
            assert_eq!(list[list.len() - 1]["type"], "MojangAPI");
        }
    }

    #[test]
    fn config_written_by_older_builds_gets_mojang_added() {
        let old: Value = json!({ "loadlist": source_entries() });
        let merged = merge_config(Some(&old.to_string()), true).unwrap();
        let parsed: Value = serde_json::from_str(&merged).unwrap();
        let list = parsed["loadlist"].as_array().unwrap();
        assert_eq!(list.len(), SKIN_NAMESPACES.len() + 1);
        assert_eq!(list[list.len() - 1]["type"], "MojangAPI");
    }

    #[test]
    fn user_sources_are_not_given_an_extra_mojang_entry() {
        let existing = r#"{"loadlist": [{"name": "TLauncher", "type": "ElyByAPI", "root": "https://example.test/"}]}"#;
        let merged = merge_config(Some(existing), true).unwrap();
        assert!(!merged.contains("MojangAPI"));
    }

    #[test]
    fn disabling_removes_only_our_entries() {
        let existing = r#"{"loadlist": [{"name": "TLauncher", "type": "ElyByAPI", "root": "https://example.test/"}]}"#;
        let enabled = merge_config(Some(existing), true).unwrap();
        let disabled = merge_config(Some(&enabled), false).unwrap();
        let parsed: Value = serde_json::from_str(&disabled).unwrap();
        let list = parsed["loadlist"].as_array().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["name"], "TLauncher");
    }

    #[test]
    fn registry_entries_resolve_root_plus_username() {
        let entries = source_entries();
        assert_eq!(entries.len(), SKIN_NAMESPACES.len());
        for (index, entry) in entries.iter().enumerate() {
            assert_eq!(entry["type"], "ElyByAPI");
            let root = entry["root"].as_str().unwrap();
            assert_eq!(root, shard_root(index));
            assert!(root.ends_with('/'));
            let resolved = format!("{root}Notch");
            assert!(resolved.starts_with("https://mantledb.sh/v2/"));
            assert!(resolved.ends_with("/skins/Notch"));
        }
    }

    #[test]
    fn public_record_matches_csl_elyby_shape() {
        let classic = public_record("https://pomf2.lain.la/f/abc.png", false);
        assert_eq!(classic["SKIN"]["url"], "https://pomf2.lain.la/f/abc.png");
        assert!(classic["SKIN"].get("metadata").is_none());

        let slim = public_record("https://pomf2.lain.la/f/abc.png", true);
        assert_eq!(slim["SKIN"]["metadata"]["model"], "slim");
    }

    #[test]
    fn shard_is_stable_and_in_range() {
        assert_eq!(shard_for("Notch"), shard_for("Notch"));
        for name in ["Notch", "Player_123", "Steve", "Alex"] {
            assert!(shard_for(name) < SKIN_NAMESPACES.len());
        }
    }

    #[test]
    fn validates_skin_dimensions() {
        let steve = include_bytes!("../assets/steve.png");
        assert!(validate_skin_png(steve).is_ok());
        assert!(validate_skin_png(b"not a png").is_err());
    }
}
