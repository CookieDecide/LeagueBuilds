use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use std::path::PathBuf;
#[cfg(target_os = "windows")]
use winreg::enums::*;
#[cfg(target_os = "windows")]
use winreg::RegKey;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex, OnceLock,
};
use std::time::Duration;

use tokio::time::sleep;

/// A request without an answer must not block the automatic import.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// After this many failed imports for the same champion the bridge waits for the next champion.
const MAX_IMPORT_ATTEMPTS: u32 = 3;
/// Marks the item set that belongs to this app. All other sets belong to the player.
const ITEM_SET_UID: &str = "1";
/// Marks the rune page that belongs to this app. All other pages belong to the player.
const RUNE_PAGE_PREFIX: &str = "LeagueBuilds ";

pub fn server_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(|error| format!("failed to create HTTP client: {error}"))
}

#[derive(Deserialize)]
struct BuildApiResponse {
    #[serde(rename = "championId")]
    champion_id: String,
    runes: String,
    summ: String,
    item: String,
    start_item: String,
    item_build: String,
    boots: String,
    champion: String,
}

#[derive(Clone, Deserialize, Serialize)]
struct RuneLoadout {
    #[serde(rename = "primaryStyle")]
    primary_style: u64,
    #[serde(rename = "primaryPerk1")]
    primary_perk1: u64,
    #[serde(rename = "primaryPerk2")]
    primary_perk2: u64,
    #[serde(rename = "primaryPerk3")]
    primary_perk3: u64,
    #[serde(rename = "primaryPerk4")]
    primary_perk4: u64,
    #[serde(rename = "subStyle")]
    sub_style: u64,
    #[serde(rename = "subPerk1")]
    sub_perk1: u64,
    #[serde(rename = "subPerk2")]
    sub_perk2: u64,
    offense: u64,
    flex: u64,
    defense: u64,
}

#[derive(Clone)]
struct ParsedBuild {
    champion_id: String,
    champion: String,
    runes: Vec<RuneLoadout>,
    summoners: Vec<u64>,
    items: Vec<u64>,
    starter_sets: Vec<Vec<u64>>,
    item_build_paths: Vec<Vec<u64>>,
    boots: Vec<u64>,
}

#[derive(Clone)]
struct BridgeSettings {
    server_ip: String,
    summoner_name: String,
    import_runes: bool,
    import_items: bool,
    import_summoners: bool,
    flash_position: String,
    rune_option_index: usize,
}

struct BridgeState {
    settings: Mutex<BridgeSettings>,
    running: AtomicBool,
    league_connected: AtomicBool,
    last_applied: Mutex<Option<BridgeAppliedState>>,
}

#[derive(Clone, Serialize)]
pub struct BridgeAppliedState {
    champion_id: String,
    position: String,
    summoner_name: String,
    rune_option_index: usize,
    // Counts the imports, so the UI also notices a new import of the same champion.
    import_id: u64,
    error: Option<String>,
}

struct LockfileInfo {
    port: String,
    password: String,
    protocol: String,
}

struct LcuConnection {
    client: reqwest::Client,
    base_url: String,
    password: String,
}

static BRIDGE_STATE: OnceLock<Arc<BridgeState>> = OnceLock::new();

fn bridge_state() -> Arc<BridgeState> {
    BRIDGE_STATE
        .get_or_init(|| {
            Arc::new(BridgeState {
                settings: Mutex::new(BridgeSettings {
                    server_ip: String::new(),
                    summoner_name: String::new(),
                    import_runes: true,
                    import_items: true,
                    import_summoners: true,
                    flash_position: "d".to_string(),
                    rune_option_index: 0,
                }),
                running: AtomicBool::new(false),
                league_connected: AtomicBool::new(false),
                last_applied: Mutex::new(None),
            })
        })
        .clone()
}

fn candidate_lockfiles() -> Vec<(PathBuf, &'static str)> {
    let mut candidates: Vec<(PathBuf, &'static str)> = Vec::new();

    // Try registry lookup first on Windows
    #[cfg(target_os = "windows")]
    {
        if let Some(install_dir) = find_league_install_from_registry() {
            candidates.push((install_dir.join("lockfile"), "registry"));
        }
    }

    if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
        let base = PathBuf::from(local_app_data);
        candidates.push((base.join("Riot Games").join("League of Legends").join("lockfile"), "local_appdata"));
    }

    if let Ok(program_files) = std::env::var("PROGRAMFILES") {
        candidates.push((PathBuf::from(program_files).join("Riot Games").join("League of Legends").join("lockfile"), "program_files"));
    }

    candidates.push((PathBuf::from(r"C:\Riot Games\League of Legends\lockfile"), "c_default"));

    candidates
}

/// On Windows attempt to read the uninstall registry keys to find the League install location.
#[cfg(target_os = "windows")]
fn find_league_install_from_registry() -> Option<PathBuf> {
    // Check both 64-bit and 32-bit uninstall hives under HKLM and also HKCU (per-user installs)
    let roots = [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER];
    let subkeys = [
        "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Uninstall",
        "SOFTWARE\\Wow6432Node\\Microsoft\\Windows\\CurrentVersion\\Uninstall",
    ];

    for &root in &roots {
        let reg_root = RegKey::predef(root);
        for sub in &subkeys {
            if let Ok(key) = reg_root.open_subkey(sub) {
                for item in key.enum_keys().filter_map(Result::ok) {
                    if let Ok(subk) = key.open_subkey(&item) {
                        // Look for DisplayName that mentions League
                        if let Ok(display_name) = subk.get_value::<String, &str>("DisplayName") {
                            if display_name.to_lowercase().contains("league") {
                                // Prefer InstallLocation value
                                if let Ok(install_loc) = subk.get_value::<String, &str>("InstallLocation") {
                                    if !install_loc.is_empty() {
                                        let install_loc = install_loc.trim().trim_matches('"').to_string();
                                        return Some(PathBuf::from(install_loc));
                                    }
                                }

                                // Fallback: try DisplayIcon or UninstallString to extract path
                                if let Ok(display_icon) = subk.get_value::<String, &str>("DisplayIcon") {
                                    let path_part = display_icon.split(',').next().unwrap_or("").trim().trim_matches('"').to_string();
                                    if !path_part.is_empty() {
                                        if let Some(parent) = std::path::Path::new(&path_part).parent() {
                                            return Some(parent.to_path_buf());
                                        }
                                    }
                                }

                                if let Ok(uninstall_string) = subk.get_value::<String, &str>("UninstallString") {
                                    // Try to extract a path from a quoted executable path
                                    let extract = uninstall_string.split_whitespace().next().unwrap_or("");
                                    let extract = extract.trim().trim_matches('"');
                                    if !extract.is_empty() {
                                        if let Some(parent) = std::path::Path::new(&extract).parent() {
                                            return Some(parent.to_path_buf());
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    None
}

#[cfg(not(target_os = "windows"))]
fn find_league_install_from_registry() -> Option<PathBuf> {
    None
}

fn find_lockfile_path() -> Option<(PathBuf, String)> {
    for (path, source) in candidate_lockfiles().into_iter() {
        if path.exists() {
            return Some((path, source.to_string()));
        }
    }

    None
}

fn read_lockfile(path: &PathBuf) -> Result<LockfileInfo, String> {
    let content = std::fs::read_to_string(path)
        .map_err(|error| format!("failed to read LCU lockfile: {error}"))?;
    let parts: Vec<&str> = content.trim().split(':').collect();

    if parts.len() < 5 {
        return Err("invalid LCU lockfile format".to_string());
    }

    Ok(LockfileInfo {
        port: parts[2].to_string(),
        password: parts[3].to_string(),
        protocol: parts[4].to_string(),
    })
}

fn build_lcu_connection(lockfile: &LockfileInfo) -> Result<LcuConnection, String> {
    let client = reqwest::Client::builder()
        // Match common LCU client libraries: trust loopback endpoint and rely on lockfile auth.
        .danger_accept_invalid_certs(true)
        .timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(|error| format!("failed to create LCU client: {error}"))?;

    Ok(LcuConnection {
        client,
        base_url: format!("{}://127.0.0.1:{}", lockfile.protocol, lockfile.port),
        password: lockfile.password.clone(),
    })
}

async fn lcu_request(
    connection: &LcuConnection,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> Result<reqwest::Response, String> {
    let url = format!("{}/{}", connection.base_url, path.trim_start_matches('/'));
    let mut request = connection
        .client
        .request(method, url)
        .basic_auth("riot", Some(connection.password.as_str()));

    if let Some(body) = body {
        request = request.json(&body);
    }

    request
        .send()
        .await
        .map_err(|error| format!("LCU request failed: {error}"))
}

async fn lcu_get_json(connection: &LcuConnection, path: &str) -> Result<Value, String> {
    let response = lcu_request(connection, Method::GET, path, None).await?;

    if !response.status().is_success() {
        return Err(format!("LCU GET {} failed with {}", path, response.status()));
    }

    response
        .json::<Value>()
        .await
        .map_err(|error| format!("invalid LCU JSON response: {error}"))
}

async fn lcu_send_json(
    connection: &LcuConnection,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> Result<(), String> {
    let response = lcu_request(connection, method, path, body).await?;

    if !response.status().is_success() {
        return Err(format!("LCU request {} failed with {}", path, response.status()));
    }

    Ok(())
}

fn parse_jsonish<T: DeserializeOwned>(raw: &str) -> Result<T, String> {
    let normalized = raw.replace('\'', "\"");
    serde_json::from_str::<T>(&normalized).map_err(|error| format!("failed to parse build payload: {error}"))
}

async fn request_build(
    server_ip: &str,
    champion_id: &str,
    position: &str,
    summoner_name: &str,
) -> Result<ParsedBuild, String> {
    let client = server_client()?;
    let base_url = resolve_server_base_url(server_ip)?;
    let mut endpoint = format!("{}/builds_v1/{}", base_url, champion_id.trim());

    if !position.trim().is_empty() {
        endpoint.push('/');
        endpoint.push_str(&position.trim().to_lowercase());
    }

    let response = client
        .get(&endpoint)
        .header("Summoner", summoner_name.trim())
        .send()
        .await
        .map_err(|error| format!("request failed: {error}"))?;

    if !response.status().is_success() {
        return Err(format!("build request failed with {}", response.status()));
    }

    let response = response
        .json::<BuildApiResponse>()
        .await
        .map_err(|error| format!("invalid build response: {error}"))?;

    Ok(ParsedBuild {
        champion_id: response.champion_id,
        champion: response.champion,
        runes: parse_jsonish::<Vec<RuneLoadout>>(&response.runes)?,
        summoners: parse_jsonish::<Vec<u64>>(&response.summ)?,
        items: parse_jsonish::<Vec<u64>>(&response.item)?,
        starter_sets: parse_jsonish::<Vec<Vec<u64>>>(&response.start_item)?,
        item_build_paths: parse_jsonish::<Vec<Vec<u64>>>(&response.item_build)?,
        boots: parse_jsonish::<Vec<u64>>(&response.boots)?,
    })
}

fn resolve_server_base_url(server_input: &str) -> Result<String, String> {
    let trimmed = server_input.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err("server URL is empty".to_string());
    }

    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        return Ok(trimmed.to_string());
    }

    Ok(format!("http://{}:12345", trimmed))
}

async fn fetch_current_champion(connection: &LcuConnection) -> Result<Option<u64>, String> {
    // Prefer my-selection for earlier detection (before final lock-in).
    let my_selection_response = lcu_request(connection, Method::GET, "/lol-champ-select/v1/session/my-selection", None).await?;

    if my_selection_response.status().is_success() {
        let payload = my_selection_response
            .json::<Value>()
            .await
            .map_err(|error| format!("invalid my-selection response: {error}"))?;

        if let Some(champion_id) = payload.get("championId").and_then(Value::as_u64).filter(|value| *value != 0) {
            return Ok(Some(champion_id));
        }

        if let Some(champion_pick_intent) = payload
            .get("championPickIntent")
            .and_then(Value::as_u64)
            .filter(|value| *value != 0)
        {
            return Ok(Some(champion_pick_intent));
        }
    }

    // Fall back to session actions to catch local picks that are selected but not yet locked.
    let session_response = lcu_request(connection, Method::GET, "/lol-champ-select/v1/session", None).await?;
    if session_response.status().is_success() {
        let session = session_response
            .json::<Value>()
            .await
            .map_err(|error| format!("invalid session response: {error}"))?;

        if let Some(local_cell_id) = session.get("localPlayerCellId").and_then(Value::as_i64) {
            if let Some(actions) = session.get("actions").and_then(Value::as_array) {
                for action_set in actions {
                    let Some(action_entries) = action_set.as_array() else {
                        continue;
                    };

                    for action in action_entries {
                        let actor_cell_id = action.get("actorCellId").and_then(Value::as_i64).unwrap_or(-1);
                        let action_type = action.get("type").and_then(Value::as_str).unwrap_or("");
                        let champion_id = action.get("championId").and_then(Value::as_u64).unwrap_or(0);

                        if actor_cell_id == local_cell_id && action_type == "pick" && champion_id != 0 {
                            return Ok(Some(champion_id));
                        }
                    }
                }
            }
        }
    }

    let response = lcu_request(connection, Method::GET, "/lol-champ-select/v1/current-champion", None).await?;

    if !response.status().is_success() {
        return Ok(None);
    }

    let payload = response
        .json::<Value>()
        .await
        .map_err(|error| format!("invalid champion response: {error}"))?;

    Ok(payload.as_u64().filter(|value| *value != 0))
}

async fn fetch_position(connection: &LcuConnection) -> Result<String, String> {
    let session = lcu_get_json(connection, "/lol-champ-select/v1/session").await?;

    let allow_battle_boost = session
        .get("allowBattleBoost")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let allow_rerolling = session
        .get("allowRerolling")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let bench_enabled = session
        .get("benchEnabled")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    if allow_battle_boost && allow_rerolling && bench_enabled {
        return Ok("aram".to_string());
    }

    let local_player_cell_id = session
        .get("localPlayerCellId")
        .and_then(Value::as_i64)
        .ok_or_else(|| "missing localPlayerCellId from LCU session".to_string())?;

    let summoner = lcu_get_json(
        connection,
        &format!("/lol-champ-select/v1/summoners/{local_player_cell_id}"),
    )
    .await?;

    Ok(summoner
        .get("assignedPosition")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string())
}

async fn fetch_current_summoner_name(connection: &LcuConnection) -> Result<String, String> {
    let payload = lcu_get_json(connection, "/lol-summoner/v1/current-summoner").await?;
    let display_name = payload.get("displayName").and_then(Value::as_str).unwrap_or("");
    let game_name = payload.get("gameName").and_then(Value::as_str).unwrap_or("");
    let internal_name = payload.get("internalName").and_then(Value::as_str).unwrap_or("");

    if !display_name.is_empty() {
        Ok(display_name.to_string())
    } else if !game_name.is_empty() {
        Ok(game_name.to_string())
    } else if !internal_name.is_empty() {
        Ok(internal_name.to_string())
    } else {
        Ok(payload
            .get("summonerId")
            .and_then(Value::as_i64)
            .map(|value| value.to_string())
            .unwrap_or_else(|| "INCOGNITO".to_string()))
    }
}

async fn fetch_summoner_id(connection: &LcuConnection) -> Result<i64, String> {
    lcu_get_json(connection, "/lol-summoner/v1/current-summoner/account-and-summoner-ids")
        .await?
        .get("summonerId")
        .and_then(Value::as_i64)
        .ok_or_else(|| "missing summonerId from LCU response".to_string())
}

fn build_itemset_body(
    champion_id: &str,
    champion_name: &str,
    starter_sets: &[Vec<u64>],
    item_build_paths: &[Vec<u64>],
    core_items: &[u64],
    boots: &[u64],
) -> Value {
    let mut blocks = Vec::new();

    for (index, start_set) in starter_sets.iter().enumerate() {
        blocks.push(json!({
            "type": format!("Start Items {}", index + 1),
            "items": start_set.iter().map(|item_id| json!({"count": 1, "id": item_id.to_string()})).collect::<Vec<_>>(),
            "hideIfSummonerSpell": "",
            "showIfSummonerSpell": ""
        }));
    }

    if !boots.is_empty() {
        blocks.push(json!({
            "type": "Boots",
            "items": boots.iter().map(|item_id| json!({"count": 1, "id": item_id.to_string()})).collect::<Vec<_>>(),
            "hideIfSummonerSpell": "",
            "showIfSummonerSpell": ""
        }));
    }

    for (index, path) in item_build_paths.iter().enumerate() {
        blocks.push(json!({
            "type": format!("Build {}", index + 1),
            "items": path.iter().map(|item_id| json!({"count": 1, "id": item_id.to_string()})).collect::<Vec<_>>(),
            "hideIfSummonerSpell": "",
            "showIfSummonerSpell": ""
        }));
    }

    if !core_items.is_empty() {
        blocks.push(json!({
            "type": "Core Items",
            "items": core_items.iter().map(|item_id| json!({"count": 1, "id": item_id.to_string()})).collect::<Vec<_>>(),
            "hideIfSummonerSpell": "",
            "showIfSummonerSpell": ""
        }));
    }

    json!({
        "associatedChampions": [champion_id],
        "associatedMaps": [],
        "blocks": blocks,
        "map": "any",
        "mode": "any",
        "preferredItemSlots": [],
        "sortrank": 1,
        "startedFrom": "blank",
        "title": champion_name,
        "type": "custom",
        "uid": ITEM_SET_UID
    })
}

fn page_id(page: &Value) -> Option<i64> {
    page.get("id").and_then(Value::as_i64)
}

/// The page to overwrite if all slots are in use: one that an older version of this app has left behind
/// (named like a champion), otherwise the one that was not changed for the longest time.
fn choose_page_to_replace<'a>(pages: &'a [Value], champion_names: &[String]) -> Option<&'a Value> {
    let flag = |page: &Value, key: &str| page.get(key).and_then(Value::as_bool);
    pages
        .iter()
        // The client locks the pages that are used for Quick Play.
        .filter(|page| flag(page, "isTemporary") != Some(true) && flag(page, "isDeletable") != Some(false))
        .min_by_key(|page| {
            let name = page.get("name").and_then(Value::as_str).unwrap_or("");
            let from_app = champion_names.iter().any(|champion| champion == name);
            (!from_app, page.get("lastModified").and_then(Value::as_u64).unwrap_or(0))
        })
}

async fn fetch_champion_names(connection: &LcuConnection) -> Vec<String> {
    let champions = lcu_get_json(connection, "/lol-game-data/assets/v1/champion-summary.json")
        .await
        .unwrap_or_default();
    champions
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|champion| [champion.get("name"), champion.get("alias")])
        .filter_map(|name| name.and_then(Value::as_str).map(str::to_string))
        .collect()
}

/// Writes the runes to the app's own rune page and activates it. The player's pages stay as they are,
/// unless there is no free slot: then the app takes over one page and uses only that one from then on.
/// A temporary page would need no free slot, but the client replaces those in champ select.
async fn set_perks(
    connection: &LcuConnection,
    rune: &RuneLoadout,
    champion_name: &str,
) -> Result<(), String> {
    // Without quickPlayChampionIds: the client locks a page with that field, so the player could not delete it.
    let body = json!({
        "name": format!("{RUNE_PAGE_PREFIX}{champion_name}"),
        "primaryStyleId": rune.primary_style,
        "subStyleId": rune.sub_style,
        "selectedPerkIds": [
            rune.primary_perk1,
            rune.primary_perk2,
            rune.primary_perk3,
            rune.primary_perk4,
            rune.sub_perk1,
            rune.sub_perk2,
            rune.offense,
            rune.flex,
            rune.defense,
        ],
        "current": true
    });

    let pages = lcu_get_json(connection, "/lol-perks/v1/pages").await?;
    let pages = pages.as_array().ok_or_else(|| "could not read the rune pages".to_string())?;
    let active_page_id = pages
        .iter()
        .find(|page| page.get("current").and_then(Value::as_bool) == Some(true))
        .and_then(page_id);
    let mut target = pages.iter().find(|page| {
        page.get("name").and_then(Value::as_str).is_some_and(|name| name.starts_with(RUNE_PAGE_PREFIX))
            && page.get("isTemporary").and_then(Value::as_bool) != Some(true)
    });

    if target.is_none() {
        let inventory = lcu_get_json(connection, "/lol-perks/v1/inventory").await?;
        if inventory.get("canAddCustomPage").and_then(Value::as_bool) == Some(false) {
            target = choose_page_to_replace(pages, &fetch_champion_names(connection).await);
            if target.is_none() {
                return Err("The League client has no rune page that can be used for the import.".to_string());
            }
        }
    }

    let id = if let Some(id) = target.and_then(page_id) {
        lcu_send_json(connection, Method::PUT, &format!("/lol-perks/v1/pages/{id}"), Some(body)).await?;
        id
    } else {
        let response = lcu_request(connection, Method::POST, "/lol-perks/v1/pages", Some(body)).await?;
        if !response.status().is_success() {
            return Err(format!("The League client refused the rune page ({}).", response.status()));
        }
        let page = response
            .json::<Value>()
            .await
            .map_err(|error| format!("invalid rune page response: {error}"))?;
        page_id(&page).ok_or_else(|| "missing id of the new rune page".to_string())?
    };

    // The client also stores pages it cannot use and only marks them as invalid.
    let path = format!("/lol-perks/v1/pages/{id}");
    if lcu_get_json(connection, &path).await?.get("isValid").and_then(Value::as_bool) != Some(false) {
        return Ok(());
    }

    let _ = match target {
        Some(page) => lcu_send_json(connection, Method::PUT, &path, Some(page.clone())).await,
        None => lcu_send_json(connection, Method::DELETE, &path, None).await,
    };
    if let Some(active_page_id) = active_page_id {
        let _ = lcu_send_json(connection, Method::PUT, "/lol-perks/v1/currentpage", Some(json!(active_page_id))).await;
    }
    Err("The League client did not accept these runes. Your own rune pages were not changed.".to_string())
}

async fn set_summoners(connection: &LcuConnection, summoners: &[u64], flash_position: &str) -> Result<(), String> {
    if summoners.len() < 2 {
        return Ok(());
    }

    let flash_id = 4_u64;
    let prefer_flash_on_d = flash_position.eq_ignore_ascii_case("d");
    let mut spell1_id = summoners[0];
    let mut spell2_id = summoners[1];

    if summoners.contains(&flash_id) {
        let fallback_other = if spell1_id == flash_id {
            spell2_id
        } else if spell2_id == flash_id {
            spell1_id
        } else {
            summoners
                .iter()
                .copied()
                .find(|spell_id| *spell_id != flash_id)
                .unwrap_or(spell2_id)
        };

        if prefer_flash_on_d {
            spell1_id = flash_id;
            spell2_id = fallback_other;
        } else {
            spell1_id = fallback_other;
            spell2_id = flash_id;
        }
    }

    let body = json!({
        "spell1Id": spell1_id,
        "spell2Id": spell2_id
    });

    lcu_send_json(
        connection,
        Method::PATCH,
        "/lol-champ-select/v1/session/my-selection",
        Some(body),
    )
    .await
}

/// Puts the app's item set into the player's list. Only the app's own earlier set is replaced.
fn merge_item_set(item_sets: &mut Value, new_set: Value) -> Result<(), String> {
    let sets = item_sets
        .get_mut("itemSets")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| "could not read the existing item sets".to_string())?;

    sets.retain(|set| set.get("uid").and_then(Value::as_str) != Some(ITEM_SET_UID));
    sets.insert(0, new_set);
    Ok(())
}

async fn set_itemset(connection: &LcuConnection, build: &ParsedBuild, champion_name: &str) -> Result<(), String> {
    let summoner_id = fetch_summoner_id(connection).await?;
    let path = format!("/lol-item-sets/v1/item-sets/{summoner_id}/sets");

    // The client only stores the whole list, so the existing sets have to be sent back.
    let mut item_sets = lcu_get_json(connection, &path).await?;
    merge_item_set(
        &mut item_sets,
        build_itemset_body(
            &build.champion_id,
            champion_name,
            &build.starter_sets,
            &build.item_build_paths,
            &build.items,
            &build.boots,
        ),
    )?;

    lcu_send_json(connection, Method::PUT, &path, Some(item_sets)).await
}

/// Imports everything that is switched on and returns the rune option that was used.
async fn apply_build_to_lcu(
    connection: &LcuConnection,
    champion_id: u64,
    build: &ParsedBuild,
    settings: &BridgeSettings,
    rune_option_index: usize,
) -> Result<usize, String> {
    if !settings.import_runes && !settings.import_summoners && !settings.import_items {
        eprintln!("LeagueBuilds LCU bridge import skipped: all import options are disabled.");
    }

    let rune_option_index = if rune_option_index < build.runes.len() {
        rune_option_index
    } else {
        0
    };
    let champion_name = if build.champion.is_empty() {
        champion_id.to_string()
    } else {
        build.champion.clone()
    };

    // A problem with the runes must not keep the spells and items from being imported.
    let mut result = Ok(rune_option_index);

    if settings.import_runes {
        let imported = match build.runes.get(rune_option_index) {
            Some(rune) => set_perks(connection, rune, &champion_name).await,
            None => Err("The server has no runes for this champion.".to_string()),
        };
        if let Err(error) = imported {
            result = Err(error);
        }
    }

    if settings.import_summoners {
        if let Err(error) = set_summoners(connection, &build.summoners, &settings.flash_position).await {
            // Outside champ select this endpoint is commonly unavailable; keep importing other configured data.
            eprintln!("LeagueBuilds LCU bridge could not set summoner spells (continuing): {error}");
        }
    }

    if settings.import_items {
        if let Err(error) = set_itemset(connection, build, &champion_name).await {
            result = result.and(Err(error));
        }
    }

    result
}

fn record_import(
    state: &BridgeState,
    champion_id: u64,
    position: &str,
    summoner_name: &str,
    rune_option_index: usize,
    error: Option<String>,
) -> Result<(), String> {
    let mut last_applied = state
        .last_applied
        .lock()
        .map_err(|_| "failed to acquire LCU bridge state lock".to_string())?;
    let import_id = last_applied.as_ref().map_or(1, |applied| applied.import_id + 1);

    *last_applied = Some(BridgeAppliedState {
        champion_id: champion_id.to_string(),
        position: position.trim().to_lowercase(),
        summoner_name: summoner_name.to_string(),
        rune_option_index,
        import_id,
        error,
    });
    Ok(())
}

async fn run_lcu_bridge(state: Arc<BridgeState>) {
    let mut last_champion: Option<u64> = None;
    let mut failed_imports = (0_u64, 0_u32); // champion and number of failed attempts
    let mut last_lockfile_path: Option<String> = None;

    loop {
        let settings = state.settings.lock().unwrap().clone();

        if let Some((lockfile_path, method)) = find_lockfile_path() {
            let lockfile_path_string = lockfile_path.to_string_lossy().to_string();
            if last_lockfile_path.as_deref() != Some(lockfile_path_string.as_str()) {
                eprintln!("LeagueBuilds LCU bridge using lockfile (method: {}): {}", method, lockfile_path_string);
                last_lockfile_path = Some(lockfile_path_string);
            }

            match read_lockfile(&lockfile_path).and_then(|lockfile| build_lcu_connection(&lockfile)) {
                Ok(connection) => {
                    let current_champion = fetch_current_champion(&connection).await;
                    state.league_connected.store(current_champion.is_ok(), Ordering::SeqCst);

                    match current_champion {
                        Ok(Some(champion_id)) if Some(champion_id) != last_champion => {
                            let position = fetch_position(&connection).await.unwrap_or_default();
                            let summoner_name = if settings.summoner_name.trim().is_empty() {
                                fetch_current_summoner_name(&connection)
                                    .await
                                    .unwrap_or_else(|_| "INCOGNITO".to_string())
                            } else {
                                settings.summoner_name.clone()
                            };

                            match request_build(
                                &settings.server_ip,
                                &champion_id.to_string(),
                                &position,
                                &summoner_name,
                            )
                            .await
                            {
                                Ok(parsed_build) => {
                                    eprintln!(
                                        "LeagueBuilds LCU bridge applying build for champion {} (position: {})",
                                        champion_id,
                                        if position.is_empty() { "unknown" } else { position.as_str() }
                                    );
                                    // The selected rune option belongs to the previous champion, a new one starts with the first.
                                    match apply_build_to_lcu(&connection, champion_id, &parsed_build, &settings, 0).await {
                                        Ok(rune_option_index) => {
                                            last_champion = Some(champion_id);
                                            failed_imports = (0, 0);
                                            let _ = record_import(&state, champion_id, &position, &summoner_name, rune_option_index, None);
                                            eprintln!("LeagueBuilds LCU bridge successfully applied build.");
                                        }
                                        Err(error) => {
                                            eprintln!("LeagueBuilds LCU bridge failed to apply build: {error}");
                                            let attempts = if failed_imports.0 == champion_id { failed_imports.1 + 1 } else { 1 };
                                            failed_imports = (champion_id, attempts);
                                            if attempts >= MAX_IMPORT_ATTEMPTS {
                                                last_champion = Some(champion_id);
                                                failed_imports = (0, 0);
                                                let _ = record_import(&state, champion_id, &position, &summoner_name, 0, Some(error));
                                            }
                                        }
                                    }
                                }
                                Err(error) => {
                                    eprintln!("LeagueBuilds LCU bridge failed to fetch build: {error}");
                                }
                            }
                        }
                        Ok(Some(_)) => {}
                        Ok(None) => {
                            last_champion = None;
                        }
                        Err(error) => {
                            // Keep the last champion: importing it again would undo the rune option the player has chosen.
                            eprintln!("LeagueBuilds LCU bridge could not read current champion: {error}");
                        }
                    }
                }
                Err(error) => {
                    eprintln!("LeagueBuilds LCU bridge could not connect to the client: {error}");
                    state.league_connected.store(false, Ordering::SeqCst);
                    last_champion = None;
                }
            }
        } else {
            eprintln!("LeagueBuilds LCU bridge could not find a League lockfile.");
            state.league_connected.store(false, Ordering::SeqCst);
            last_champion = None;
            last_lockfile_path = None;
        }

        sleep(Duration::from_secs(2)).await;
    }
}

async fn apply_current_selection_once(state: &Arc<BridgeState>) -> Result<String, String> {
    let settings = state
        .settings
        .lock()
        .map_err(|_| "failed to acquire LCU bridge settings lock".to_string())?
        .clone();

    let (lockfile_path, _method) = find_lockfile_path().ok_or_else(|| "could not find a League lockfile".to_string())?;
    let connection = read_lockfile(&lockfile_path).and_then(|lockfile| build_lcu_connection(&lockfile))?;

    let champion_id = fetch_current_champion(&connection)
        .await?
        .ok_or_else(|| "no selected champion found in champ select".to_string())?;

    let position = fetch_position(&connection).await.unwrap_or_default();
    let summoner_name = if settings.summoner_name.trim().is_empty() {
        fetch_current_summoner_name(&connection)
            .await
            .unwrap_or_else(|_| "INCOGNITO".to_string())
    } else {
        settings.summoner_name.clone()
    };

    let parsed_build = request_build(
        &settings.server_ip,
        &champion_id.to_string(),
        &position,
        &summoner_name,
    )
    .await?;

    let rune_option_index = apply_build_to_lcu(
        &connection,
        champion_id,
        &parsed_build,
        &settings,
        settings.rune_option_index,
    )
    .await?;
    record_import(state, champion_id, &position, &summoner_name, rune_option_index, None)?;

    Ok(format!("Applied build for champion {champion_id}"))
}

async fn apply_specific_champion_once(
    state: &Arc<BridgeState>,
    champion_id: u64,
    position: String,
) -> Result<String, String> {
    let settings = state
        .settings
        .lock()
        .map_err(|_| "failed to acquire LCU bridge settings lock".to_string())?
        .clone();

    let (lockfile_path, _method) = find_lockfile_path().ok_or_else(|| "could not find a League lockfile".to_string())?;
    let connection = read_lockfile(&lockfile_path).and_then(|lockfile| build_lcu_connection(&lockfile))?;

    let normalized_position = position.trim().to_lowercase();
    let summoner_name = if settings.summoner_name.trim().is_empty() {
        fetch_current_summoner_name(&connection)
            .await
            .unwrap_or_else(|_| "INCOGNITO".to_string())
    } else {
        settings.summoner_name.clone()
    };

    let parsed_build = request_build(
        &settings.server_ip,
        &champion_id.to_string(),
        &normalized_position,
        &summoner_name,
    )
    .await?;

    let rune_option_index = apply_build_to_lcu(
        &connection,
        champion_id,
        &parsed_build,
        &settings,
        settings.rune_option_index,
    )
    .await?;
    record_import(state, champion_id, &normalized_position, &summoner_name, rune_option_index, None)?;

    Ok(format!("Applied build for champion {champion_id}"))
}

#[tauri::command]
pub async fn start_lcu_bridge(
    server_ip: String,
    summoner_name: String,
    import_runes: Option<bool>,
    import_items: Option<bool>,
    import_summoners: Option<bool>,
    flash_position: Option<String>,
    rune_option_index: Option<usize>,
) -> Result<String, String> {
    let state = bridge_state();

    eprintln!(
        "LeagueBuilds LCU bridge start requested (server_ip: '{}', summoner_name: '{}')",
        server_ip,
        summoner_name
    );

    {
        let mut settings = state
            .settings
            .lock()
            .map_err(|_| "failed to acquire LCU bridge settings lock".to_string())?;
        settings.server_ip = server_ip;
        settings.summoner_name = summoner_name;
        settings.import_runes = import_runes.unwrap_or(true);
        settings.import_items = import_items.unwrap_or(true);
        settings.import_summoners = import_summoners.unwrap_or(true);
        settings.flash_position = flash_position.unwrap_or_else(|| "d".to_string()).to_lowercase();
        settings.rune_option_index = rune_option_index.unwrap_or(0);
    }

    if !state.running.swap(true, Ordering::SeqCst) {
        eprintln!("LeagueBuilds LCU bridge background task started.");
        let bridge_state = state.clone();
        tauri::async_runtime::spawn(async move {
            run_lcu_bridge(bridge_state).await;
        });
    } else {
        eprintln!("LeagueBuilds LCU bridge already running; settings updated.");
    }

    Ok("LCU bridge initialized".to_string())
}

#[tauri::command]
pub async fn update_lcu_bridge_settings(
    server_ip: String,
    summoner_name: String,
    import_runes: Option<bool>,
    import_items: Option<bool>,
    import_summoners: Option<bool>,
    flash_position: Option<String>,
    rune_option_index: Option<usize>,
) -> Result<(), String> {
    let state = bridge_state();
    let mut settings = state
        .settings
        .lock()
        .map_err(|_| "failed to acquire LCU bridge settings lock".to_string())?;
    settings.server_ip = server_ip;
    settings.summoner_name = summoner_name;
    settings.import_runes = import_runes.unwrap_or(true);
    settings.import_items = import_items.unwrap_or(true);
    settings.import_summoners = import_summoners.unwrap_or(true);
    settings.flash_position = flash_position.unwrap_or_else(|| "d".to_string()).to_lowercase();
    settings.rune_option_index = rune_option_index.unwrap_or(0);
    Ok(())
}

#[tauri::command]
pub async fn is_league_connected() -> bool {
    bridge_state().league_connected.load(Ordering::SeqCst)
}

#[tauri::command]
pub async fn get_lcu_bridge_last_applied() -> Result<Option<BridgeAppliedState>, String> {
    let state = bridge_state();
    let snapshot = state
        .last_applied
        .lock()
        .map_err(|_| "failed to acquire LCU bridge state lock".to_string())?
        .clone();
    Ok(snapshot)
}

#[tauri::command]
pub async fn get_lcu_current_summoner_name() -> Result<Option<String>, String> {
    let (lockfile_path, _method) = find_lockfile_path().ok_or_else(|| "could not find a League lockfile".to_string())?;
    let connection = read_lockfile(&lockfile_path).and_then(|lockfile| build_lcu_connection(&lockfile))?;

    let summoner_name = fetch_current_summoner_name(&connection).await?;
    let trimmed = summoner_name.trim();

    if trimmed.is_empty() {
        Ok(None)
    } else {
        Ok(Some(trimmed.to_string()))
    }
}

#[tauri::command]
pub async fn retrigger_lcu_import(
    server_ip: String,
    summoner_name: String,
    import_runes: Option<bool>,
    import_items: Option<bool>,
    import_summoners: Option<bool>,
    flash_position: Option<String>,
    rune_option_index: Option<usize>,
) -> Result<String, String> {
    let state = bridge_state();

    {
        let mut settings = state
            .settings
            .lock()
            .map_err(|_| "failed to acquire LCU bridge settings lock".to_string())?;
        settings.server_ip = server_ip;
        settings.summoner_name = summoner_name;
        settings.import_runes = import_runes.unwrap_or(true);
        settings.import_items = import_items.unwrap_or(true);
        settings.import_summoners = import_summoners.unwrap_or(true);
        settings.flash_position = flash_position.unwrap_or_else(|| "d".to_string()).to_lowercase();
        settings.rune_option_index = rune_option_index.unwrap_or(0);
    }

    apply_current_selection_once(&state).await
}

#[tauri::command]
pub async fn retrigger_lcu_import_for_champion(
    server_ip: String,
    summoner_name: String,
    champion_id: String,
    position: Option<String>,
    import_runes: Option<bool>,
    import_items: Option<bool>,
    import_summoners: Option<bool>,
    flash_position: Option<String>,
    rune_option_index: Option<usize>,
) -> Result<String, String> {
    let state = bridge_state();

    {
        let mut settings = state
            .settings
            .lock()
            .map_err(|_| "failed to acquire LCU bridge settings lock".to_string())?;
        settings.server_ip = server_ip;
        settings.summoner_name = summoner_name;
        settings.import_runes = import_runes.unwrap_or(true);
        settings.import_items = import_items.unwrap_or(true);
        settings.import_summoners = import_summoners.unwrap_or(true);
        settings.flash_position = flash_position.unwrap_or_else(|| "d".to_string()).to_lowercase();
        settings.rune_option_index = rune_option_index.unwrap_or(0);
    }

    let champion_id_parsed = champion_id
        .trim()
        .parse::<u64>()
        .map_err(|_| "invalid champion_id provided for fallback import".to_string())?;

    apply_specific_champion_once(&state, champion_id_parsed, position.unwrap_or_default()).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;

    /// A League client that gives fixed answers and remembers the requests.
    fn fake_client(answers: Vec<(&'static str, Value)>) -> (LcuConnection, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port().to_string();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = requests.clone();

        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let (mut request, mut body_size) = (String::new(), 0);
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    let line = line.trim_end().to_lowercase();
                    if line.is_empty() {
                        break;
                    }
                    if let Some(size) = line.strip_prefix("content-length: ") {
                        body_size = size.parse().unwrap();
                    }
                    if request.is_empty() {
                        let mut parts = line.split(' ');
                        request = format!("{} {}", parts.next().unwrap().to_uppercase(), parts.next().unwrap());
                    }
                }
                reader.read_exact(&mut vec![0; body_size]).unwrap();
                let answer = answers.iter().find(|(key, _)| *key == request).map(|(_, value)| value.to_string());
                seen.lock().unwrap().push(request);
                let (status, body) = answer.map_or(("404 Not Found", "{}".to_string()), |body| ("200 OK", body));
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });

        let lockfile = LockfileInfo { port, password: "test".to_string(), protocol: "http".to_string() };
        (build_lcu_connection(&lockfile).unwrap(), requests)
    }

    fn runes() -> RuneLoadout {
        RuneLoadout {
            primary_style: 8100,
            primary_perk1: 8112,
            primary_perk2: 8139,
            primary_perk3: 8140,
            primary_perk4: 8106,
            sub_style: 8200,
            sub_perk1: 8226,
            sub_perk2: 8210,
            offense: 5005,
            flex: 5008,
            defense: 5001,
        }
    }

    #[test]
    fn item_sets_of_the_player_are_kept() {
        let mut item_sets = json!({"accountId": 5, "timestamp": 9, "itemSets": [
            {"uid": "a", "title": "Mine"}, {"uid": "1", "title": "Ahri"}, {"uid": "b", "title": "Mine too"}
        ]});

        merge_item_set(&mut item_sets, json!({"uid": ITEM_SET_UID, "title": "Ashe"})).unwrap();

        assert_eq!(item_sets, json!({"accountId": 5, "timestamp": 9, "itemSets": [
            {"uid": "1", "title": "Ashe"}, {"uid": "a", "title": "Mine"}, {"uid": "b", "title": "Mine too"}
        ]}));
        assert!(merge_item_set(&mut json!({}), json!({})).is_err());
    }

    fn import_runes(answers: Vec<(&'static str, Value)>) -> (Result<(), String>, Vec<String>) {
        let (connection, requests) = fake_client(answers);
        let result = tauri::async_runtime::block_on(set_perks(&connection, &runes(), "Ahri"));
        let changes = requests.lock().unwrap().iter().filter(|request| !request.starts_with("GET")).cloned().collect();
        (result, changes)
    }

    #[test]
    fn runes_go_to_a_new_page_if_the_app_has_none() {
        let (result, changes) = import_runes(vec![
            ("GET /lol-perks/v1/pages", json!([{"id": 7, "name": "Ahri", "current": true}])),
            ("GET /lol-perks/v1/inventory", json!({"canAddCustomPage": true})),
            ("POST /lol-perks/v1/pages", json!({"id": 8})),
            ("GET /lol-perks/v1/pages/8", json!({"id": 8, "isValid": true})),
        ]);
        assert_eq!(result, Ok(()));
        assert_eq!(changes, ["POST /lol-perks/v1/pages"]);
    }

    #[test]
    fn runes_replace_only_the_page_of_the_app() {
        let (result, changes) = import_runes(vec![
            (
                "GET /lol-perks/v1/pages",
                json!([{"id": 7, "name": "Mine", "current": true}, {"id": 8, "name": "LeagueBuilds Ashe"}]),
            ),
            ("PUT /lol-perks/v1/pages/8", json!({})),
            ("GET /lol-perks/v1/pages/8", json!({"id": 8, "isValid": true})),
        ]);
        assert_eq!(result, Ok(()));
        assert_eq!(changes, ["PUT /lol-perks/v1/pages/8"]);
    }

    #[test]
    fn a_page_is_taken_over_if_all_slots_are_in_use() {
        let (result, changes) = import_runes(vec![
            (
                "GET /lol-perks/v1/pages",
                json!([{"id": 7, "name": "Mine", "lastModified": 5}, {"id": 8, "name": "Ashe", "lastModified": 9}]),
            ),
            ("GET /lol-perks/v1/inventory", json!({"canAddCustomPage": false})),
            ("GET /lol-game-data/assets/v1/champion-summary.json", json!([{"name": "Ashe", "alias": "Ashe"}])),
            ("PUT /lol-perks/v1/pages/8", json!({})),
            ("GET /lol-perks/v1/pages/8", json!({"id": 8, "isValid": true})),
        ]);
        assert_eq!(result, Ok(()));
        assert_eq!(changes, ["PUT /lol-perks/v1/pages/8"]);
    }

    #[test]
    fn the_page_to_replace_is_the_oldest_one_that_is_not_locked() {
        let pages = [
            json!({"id": 1, "name": "Quick Play", "lastModified": 1, "isDeletable": false}),
            json!({"id": 2, "name": "New", "lastModified": 9, "isDeletable": true}),
            json!({"id": 3, "name": "Old", "lastModified": 4, "isDeletable": true}),
            json!({"id": 4, "name": "Recommended", "lastModified": 2, "isTemporary": true}),
        ];
        assert_eq!(choose_page_to_replace(&pages, &["Ashe".to_string()]).and_then(page_id), Some(3));
        assert!(choose_page_to_replace(&pages[..1], &[]).is_none());
    }

    #[test]
    fn invalid_runes_bring_back_the_previous_page() {
        let (result, changes) = import_runes(vec![
            ("GET /lol-perks/v1/pages", json!([{"id": 7, "name": "Mine", "current": true}])),
            ("GET /lol-perks/v1/inventory", json!({"canAddCustomPage": true})),
            ("POST /lol-perks/v1/pages", json!({"id": 8})),
            ("GET /lol-perks/v1/pages/8", json!({"id": 8, "isValid": false})),
            ("DELETE /lol-perks/v1/pages/8", json!({})),
            ("PUT /lol-perks/v1/currentpage", json!({})),
        ]);
        assert!(result.unwrap_err().contains("did not accept these runes"));
        assert_eq!(
            changes,
            ["POST /lol-perks/v1/pages", "DELETE /lol-perks/v1/pages/8", "PUT /lol-perks/v1/currentpage"]
        );
    }

    #[test]
    fn position_is_read_from_champ_select() {
        for (is_aram, expected) in [(true, "aram"), (false, "utility")] {
            let (connection, _) = fake_client(vec![
                (
                    "GET /lol-champ-select/v1/session",
                    json!({"allowBattleBoost": is_aram, "allowRerolling": is_aram, "benchEnabled": is_aram, "localPlayerCellId": 2}),
                ),
                ("GET /lol-champ-select/v1/summoners/2", json!({"assignedPosition": "utility"})),
            ]);
            assert_eq!(tauri::async_runtime::block_on(fetch_position(&connection)), Ok(expected.to_string()));
        }
    }
}
