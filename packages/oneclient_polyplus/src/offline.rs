//! Offline (cracked) social backend.
//!
//! Poly+ rejects accounts that are not signed in to Microsoft, so offline
//! accounts get a small relay meant for the cracked community: events are
//! published to a public ntfy.sh topic and every client folds the shared
//! event log into its local state. Identity is the deterministic offline UUID
//! so usernames still resolve to the same id everybody else computes.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use chrono::{DateTime, FixedOffset, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use oneclient_auth::MinecraftAccount;
use oneclient_events::ChatEvent;

use crate::models::{
    BlockedPlayer, CursorPage, Friend, FriendRequest, GroupKind, GroupMessage, GroupSummary,
    LastMessage, MAX_CURSOR_PAGE_SIZE, MAX_PAGE_SIZE, PlayerStatus, RelationshipKind,
    ResolvedPlayer, SpecialChatStatus,
};
use crate::party::{
    InvitePolicy, InviteStatus, LeftReason, MAX_PARTY_SIZE, MemberState, Party, PartyInvite,
    PartyMember, PartyPacket, PartySettings,
};
use crate::{PlusClient, PlusError};

const NTFY_URL: &str = "https://ntfy.sh";
const BUS_TOPIC: &str = "oneclient-offline-social-v1-8f3c1a6e";
const POLL_EVERY: Duration = Duration::from_secs(5);
const PRESENCE_EVERY: Duration = Duration::from_secs(15 * 60);
/// Long enough to cover a heartbeat plus network hiccups.
const ONLINE_WINDOW_SECS: i64 = 20 * 60;
const SEEN_LIMIT: usize = 4000;
const INVITE_TTL_SECS: i64 = 5 * 60;

static STORES: LazyLock<Mutex<HashMap<Uuid, Arc<Mutex<OfflineStore>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

static HTTP: LazyLock<reqwest::Client> = LazyLock::new(|| {
    oneclient_net::install_crypto_provider();
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(25))
        .tls_backend_rustls()
        .no_hickory_dns()
        .user_agent(format!("OneClient {}", env!("CARGO_PKG_VERSION")))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
});

fn fixed(dt: DateTime<Utc>) -> DateTime<FixedOffset> {
    dt.with_timezone(&FixedOffset::east_opt(0).expect("utc offset"))
}

fn now_secs() -> i64 {
    Utc::now().timestamp()
}

fn time_from_secs(secs: i64) -> DateTime<Utc> {
    DateTime::<Utc>::from_timestamp(secs, 0).unwrap_or_else(Utc::now)
}

fn err(status: u16, message: &str) -> PlusError {
    PlusError::Api {
        status,
        body: serde_json::json!({
            "error": "offline_social",
            "message": message,
        })
        .to_string(),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct FriendRec {
    since: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RequestRec {
    id: i32,
    player: Uuid,
    created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BlockRec {
    since: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct MessageRec {
    id: i64,
    sender: Uuid,
    content: String,
    sent_at: DateTime<Utc>,
    #[serde(default)]
    edited_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct GroupRec {
    id: i32,
    kind: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    members: Vec<Uuid>,
    #[serde(default = "Utc::now")]
    created_at: DateTime<Utc>,
    #[serde(default)]
    messages: Vec<MessageRec>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct ProfileRec {
    #[serde(default)]
    name: String,
    /// Unix seconds of the newest event we saw from this account.
    #[serde(default)]
    last_seen: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PartyMemberRec {
    player: Uuid,
    joined_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PartyRec {
    id: Uuid,
    leader: Uuid,
    #[serde(default = "default_policy")]
    invite_policy: String,
    #[serde(default)]
    chat_group_id: Option<i32>,
    #[serde(default)]
    members: Vec<PartyMemberRec>,
    #[serde(default)]
    updated_at: i64,
}

fn default_policy() -> String {
    "leader".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct InviteRec {
    invite: PartyInvite,
    #[serde(default)]
    party: Option<Party>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct WireGroup {
    id: i32,
    kind: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    members: Vec<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "t")]
enum BusEvent {
    #[serde(rename = "profile")]
    Profile { from: Uuid, name: String },
    #[serde(rename = "friend_req")]
    FriendReq {
        from: Uuid,
        name: String,
        id: i32,
        to: Uuid,
    },
    #[serde(rename = "friend_accept")]
    FriendAccept {
        from: Uuid,
        name: String,
        to: Uuid,
        req: i32,
    },
    #[serde(rename = "friend_decline")]
    FriendDecline {
        from: Uuid,
        name: String,
        to: Uuid,
        req: i32,
    },
    #[serde(rename = "friend_cancel")]
    FriendCancel {
        from: Uuid,
        name: String,
        to: Uuid,
        req: i32,
    },
    #[serde(rename = "friend_remove")]
    FriendRemove {
        from: Uuid,
        name: String,
        to: Uuid,
    },
    #[serde(rename = "block")]
    Block { from: Uuid, name: String, to: Uuid },
    #[serde(rename = "unblock")]
    Unblock { from: Uuid, name: String, to: Uuid },
    #[serde(rename = "status")]
    Status {
        from: Uuid,
        name: String,
        status: String,
    },
    #[serde(rename = "group_update")]
    GroupUpdate {
        from: Uuid,
        name: String,
        group: WireGroup,
    },
    #[serde(rename = "msg")]
    Msg {
        from: Uuid,
        name: String,
        group_id: i32,
        message_id: i64,
        sender: Uuid,
        content: String,
        sent_at: DateTime<FixedOffset>,
    },
    #[serde(rename = "msg_edit")]
    MsgEdit {
        from: Uuid,
        name: String,
        group_id: i32,
        message_id: i64,
        content: String,
        edited_at: DateTime<FixedOffset>,
    },
    #[serde(rename = "msg_delete")]
    MsgDelete {
        from: Uuid,
        name: String,
        group_id: i32,
        message_id: i64,
    },
    #[serde(rename = "party_invite")]
    PartyInvite {
        from: Uuid,
        name: String,
        invite: PartyInvite,
        party: Party,
    },
    #[serde(rename = "party_update")]
    PartyUpdate {
        from: Uuid,
        name: String,
        party: Party,
        at: i64,
    },
    #[serde(rename = "party_join")]
    PartyJoin {
        from: Uuid,
        name: String,
        invite_id: Uuid,
        party_id: Uuid,
        joined_at: DateTime<Utc>,
    },
    #[serde(rename = "party_invite_update")]
    PartyInviteUpdate {
        from: Uuid,
        name: String,
        invite_id: Uuid,
        status: InviteStatus,
    },
    #[serde(rename = "party_left")]
    PartyLeft {
        from: Uuid,
        name: String,
        party_id: Uuid,
        player: Uuid,
        reason: LeftReason,
    },
    #[serde(rename = "party_disband")]
    PartyDisband {
        from: Uuid,
        name: String,
        party_id: Uuid,
    },
}

impl BusEvent {
    fn actor(&self) -> (Uuid, &str) {
        match self {
            Self::Profile { from, name }
            | Self::FriendReq { from, name, .. }
            | Self::FriendAccept { from, name, .. }
            | Self::FriendDecline { from, name, .. }
            | Self::FriendCancel { from, name, .. }
            | Self::FriendRemove { from, name, .. }
            | Self::Block { from, name, .. }
            | Self::Unblock { from, name, .. }
            | Self::Status { from, name, .. }
            | Self::GroupUpdate { from, name, .. }
            | Self::Msg { from, name, .. }
            | Self::MsgEdit { from, name, .. }
            | Self::MsgDelete { from, name, .. }
            | Self::PartyInvite { from, name, .. }
            | Self::PartyUpdate { from, name, .. }
            | Self::PartyJoin { from, name, .. }
            | Self::PartyInviteUpdate { from, name, .. }
            | Self::PartyLeft { from, name, .. }
            | Self::PartyDisband { from, name, .. } => (*from, name.as_str()),
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
struct OfflineStore {
    #[serde(default)]
    friends: BTreeMap<Uuid, FriendRec>,
    #[serde(default)]
    incoming: BTreeMap<i32, RequestRec>,
    #[serde(default)]
    outgoing: BTreeMap<i32, RequestRec>,
    #[serde(default)]
    blocked: BTreeMap<Uuid, BlockRec>,
    #[serde(default)]
    groups: BTreeMap<i32, GroupRec>,
    #[serde(default)]
    profiles: BTreeMap<Uuid, ProfileRec>,
    #[serde(default)]
    status: String,
    #[serde(default)]
    party: Option<PartyRec>,
    #[serde(default)]
    party_incoming: BTreeMap<Uuid, InviteRec>,
    #[serde(default)]
    party_outgoing: BTreeMap<Uuid, InviteRec>,
    #[serde(default)]
    seen: Vec<String>,
    #[serde(default)]
    next_local: i64,
    #[serde(skip)]
    last_presence: Option<Instant>,
}

fn store_path(me: Uuid) -> Option<PathBuf> {
    oneclient_common::paths::data_dir()
        .ok()
        .map(|dir| dir.join("offline_social").join(format!("{me}.json")))
}

fn store_for(me: Uuid) -> Arc<Mutex<OfflineStore>> {
    let mut stores = STORES.lock().unwrap_or_else(|e| e.into_inner());
    Arc::clone(stores.entry(me).or_insert_with(|| {
        let loaded = store_path(me)
            .and_then(|path| std::fs::read(path).ok())
            .and_then(|bytes| serde_json::from_slice::<OfflineStore>(&bytes).ok())
            .unwrap_or_default();
        Arc::new(Mutex::new(loaded))
    }))
}

fn lock_store(store: &Arc<Mutex<OfflineStore>>) -> MutexGuard<'_, OfflineStore> {
    store.lock().unwrap_or_else(|e| e.into_inner())
}

fn save_store(me: Uuid, store: &OfflineStore) {
    let Some(path) = store_path(me) else { return };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(bytes) = serde_json::to_vec(store) {
        let _ = std::fs::write(path, bytes);
    }
}

fn stable_id(parts: &[&[u8]]) -> i32 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for part in parts {
        for byte in *part {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    let mut value = ((hash ^ (hash >> 32)) as u32 & 0x7fff_ffff) as i32;
    if value == 0 {
        value = 1;
    }
    value
}

fn dm_group_id(a: Uuid, b: Uuid) -> i32 {
    let (lo, hi) = if a.as_bytes() <= b.as_bytes() {
        (a, b)
    } else {
        (b, a)
    };
    let mut bytes = [0u8; 32];
    bytes[..16].copy_from_slice(lo.as_bytes());
    bytes[16..].copy_from_slice(hi.as_bytes());
    stable_id(&[b"dm", &bytes])
}

fn kind_from_str(kind: &str) -> GroupKind {
    match kind {
        "dm" => GroupKind::Dm,
        "group" => GroupKind::Group,
        "party" => GroupKind::Party,
        _ => GroupKind::Unknown,
    }
}

fn to_message(rec: &MessageRec) -> GroupMessage {
    GroupMessage {
        id: rec.id,
        sender: rec.sender,
        content: rec.content.clone(),
        sent_at: fixed(rec.sent_at),
        edited_at: rec.edited_at.map(fixed),
        session_invite: None,
    }
}

fn group_summary(group: &GroupRec) -> GroupSummary {
    GroupSummary {
        id: group.id,
        kind: kind_from_str(&group.kind),
        name: group.name.clone(),
        members: group.members.clone(),
        last_message: group.messages.last().map(|message| LastMessage {
            content: message.content.clone(),
            sender: message.sender,
            sent_at: fixed(message.sent_at),
        }),
        unread: false,
        special: false,
        awaiting_reply: false,
    }
}

fn group_activity(group: &GroupRec) -> DateTime<Utc> {
    group
        .messages
        .last()
        .map(|message| message.sent_at)
        .unwrap_or(group.created_at)
}

fn profile_online(store: &OfflineStore, player: Uuid, now: i64) -> bool {
    store
        .profiles
        .get(&player)
        .is_some_and(|profile| now - profile.last_seen <= ONLINE_WINDOW_SECS)
}

fn update_profile(store: &mut OfflineStore, player: Uuid, name: &str, seen: i64) {
    let profile = store.profiles.entry(player).or_default();
    if !name.is_empty() {
        profile.name = name.to_string();
    }
    if seen > profile.last_seen {
        profile.last_seen = seen;
    }
}

fn party_view(store: &OfflineStore, me: Uuid, rec: &PartyRec, now: i64) -> Party {
    Party {
        id: rec.id,
        leader: rec.leader,
        settings: PartySettings {
            invite_policy: if rec.invite_policy == "members" {
                InvitePolicy::Members
            } else {
                InvitePolicy::Leader
            },
        },
        chat_group_id: rec.chat_group_id,
        members: rec
            .members
            .iter()
            .map(|member| PartyMember {
                player: member.player,
                joined_at: member.joined_at,
                online: member.player == me || profile_online(store, member.player, now),
                state: None::<MemberState>,
            })
            .collect(),
    }
}

fn party_rec_from(party: &Party, at: i64) -> PartyRec {
    PartyRec {
        id: party.id,
        leader: party.leader,
        invite_policy: match party.settings.invite_policy {
            InvitePolicy::Members => "members".to_string(),
            InvitePolicy::Leader => "leader".to_string(),
        },
        chat_group_id: party.chat_group_id,
        members: party
            .members
            .iter()
            .map(|member| PartyMemberRec {
                player: member.player,
                joined_at: member.joined_at,
            })
            .collect(),
        updated_at: at,
    }
}

fn wire_group(group: &GroupRec) -> WireGroup {
    WireGroup {
        id: group.id,
        kind: group.kind.clone(),
        name: group.name.clone(),
        members: group.members.clone(),
    }
}

fn random_id(store: &OfflineStore) -> i32 {
    loop {
        let id = (rand::random::<u32>() & 0x7fff_ffff) as i32;
        if id != 0
            && !store.incoming.contains_key(&id)
            && !store.outgoing.contains_key(&id)
            && !store.groups.contains_key(&id)
        {
            return id;
        }
    }
}

fn random_group_id(store: &OfflineStore) -> i32 {
    loop {
        let id = (rand::random::<u32>() & 0x7fff_ffff) as i32;
        if id != 0 && !store.groups.contains_key(&id) {
            return id;
        }
    }
}

fn random_message_id(store: &mut OfflineStore) -> i64 {
    store.next_local = store.next_local.wrapping_add(1);
    let now = Utc::now().timestamp_millis();
    now.saturating_mul(1000).saturating_add(store.next_local.rem_euclid(1000))
}

fn push_seen(store: &mut OfflineStore, id: &str) -> bool {
    if store.seen.iter().any(|known| known == id) {
        return false;
    }
    store.seen.push(id.to_string());
    if store.seen.len() > SEEN_LIMIT {
        let cut = store.seen.len() - SEEN_LIMIT;
        store.seen.drain(..cut);
    }
    true
}

async fn publish(me: Uuid, name: &str, event: BusEvent) -> Result<(), PlusError> {
    let payload = serde_json::to_string(&event)
        .map_err(|err| PlusError::Request(oneclient_net::RequestError::SerializeError(err)))?;
    let response = HTTP
        .post(format!("{NTFY_URL}/{BUS_TOPIC}"))
        .header(reqwest::header::CONTENT_TYPE, "text/plain")
        .body(payload)
        .send()
        .await?;
    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        return Err(PlusError::Api {
            status: status.as_u16(),
            body,
        });
    }

    let store = store_for(me);
    let mut guard = lock_store(&store);
    let now = now_secs();
    update_profile(&mut guard, me, name, now);
    guard.last_presence = Some(Instant::now());
    save_store(me, &guard);
    Ok(())
}

async fn publish_logged(me: Uuid, name: &str, event: BusEvent) {
    if let Err(err) = publish(me, name, event).await {
        tracing::warn!("[offline social] could not publish event: {err:#}");
    }
}

// ---------------------------------------------------------------------------
// Session loop / relay polling
// ---------------------------------------------------------------------------

pub(crate) fn spawn(client: Arc<PlusClient>) {
    tokio::spawn(async move {
        let mut restart = client.restart_signal();
        loop {
            if crate::plus_blocked() {
                tokio::select! {
                    () = tokio::time::sleep(Duration::from_secs(5)) => {}
                    _ = restart.changed() => {}
                }
                continue;
            }

            let account = match crate::session::current_account(&client.auth).await {
                Ok(Some(account)) if account.is_offline() => account,
                _ => {
                    tokio::select! {
                        () = tokio::time::sleep(Duration::from_secs(1)) => {}
                        _ = restart.changed() => {}
                    }
                    continue;
                }
            };

            client.set_session_account(Some(account.id));
            let mut session_restart = client.restart_signal();
            let connected = match run_session(&client, &account, &mut session_restart).await {
                Ok(connected) => connected,
                Err(err) => {
                    tracing::warn!(
                        "[offline social] session for {} stopped: {err:#}",
                        account.id
                    );
                    false
                }
            };
            if connected {
                client
                    .events
                    .chat(ChatEvent::ConnectionChanged { connected: false });
            }

            tokio::select! {
                () = tokio::time::sleep(Duration::from_millis(300)) => {}
                _ = restart.changed() => {}
            }
        }
    });
}

async fn run_session(
    client: &PlusClient,
    account: &MinecraftAccount,
    restart: &mut tokio::sync::watch::Receiver<u64>,
) -> Result<bool, PlusError> {
    let me = account.id;
    let store = store_for(me);
    let mut connected = false;
    let mut failures = 0u32;

    // Announce ourselves as online; any later publish also refreshes presence.
    publish(me, &account.username, BusEvent::Profile {
        from: me,
        name: account.username.clone(),
    })
    .await
    .ok();

    loop {
        if crate::plus_blocked() || !crate::social_allowed() {
            break Ok(connected);
        }
        match client.auth.default_account_for_launch().await {
            Ok(Some(current))
                if current.id == me
                    && current.is_offline()
                    && crate::session::usable(&current, crate::social_allowed()) => {}
            _ => break Ok(connected),
        }

        // Heartbeat only when we have not published anything recently.
        let needs_presence = lock_store(&store)
            .last_presence
            .is_none_or(|at| at.elapsed() >= PRESENCE_EVERY);
        if needs_presence {
            let _ = publish(
                me,
                &account.username,
                BusEvent::Profile {
                    from: me,
                    name: account.username.clone(),
                },
            )
            .await;
        }

        match poll_once(client, account, &store).await {
            Ok(()) => {
                failures = 0;
                if !connected {
                    connected = true;
                    client
                        .events
                        .chat(ChatEvent::ConnectionChanged { connected: true });
                    crate::party::connected();
                    tracing::info!("[offline social] relay connected for {me}");
                }
            }
            Err(err) => {
                failures = failures.saturating_add(1);
                tracing::warn!("[offline social] poll failed ({failures}): {err:#}");
                if connected && failures >= 3 {
                    connected = false;
                    client
                        .events
                        .chat(ChatEvent::ConnectionChanged { connected: false });
                }
            }
        }

        tokio::select! {
            () = tokio::time::sleep(POLL_EVERY) => {}
            _ = restart.changed() => break Ok(connected),
        }
    }
}

#[derive(Debug, Deserialize)]
struct NtfyItem {
    id: String,
    time: i64,
    #[serde(default)]
    event: String,
    #[serde(default)]
    message: String,
}

#[derive(Default)]
struct Processed {
    changed: bool,
    chat: Vec<ChatEvent>,
    party: Vec<PartyPacket>,
    publish: Vec<BusEvent>,
}

async fn poll_once(
    client: &PlusClient,
    account: &MinecraftAccount,
    store: &Arc<Mutex<OfflineStore>>,
) -> Result<(), PlusError> {
    let me = account.id;
    let response = HTTP
        .get(format!("{NTFY_URL}/{BUS_TOPIC}/json?poll=1&since=all"))
        .send()
        .await?;
    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        return Err(PlusError::Api {
            status: status.as_u16(),
            body,
        });
    }
    let text = response.text().await?;

    let mut items: Vec<NtfyItem> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .filter_map(|line| serde_json::from_str::<NtfyItem>(line).ok())
        .filter(|item| item.event.is_empty() || item.event == "message")
        .collect();
    // Stable sort only by the server timestamp so events published within the
    // same second keep the order ntfy returned them in.
    items.sort_by(|a, b| a.time.cmp(&b.time));

    let mut chat_events = Vec::new();
    let mut party_packets = Vec::new();
    let mut outgoing = Vec::new();
    let mut changed = false;

    {
        let mut guard = lock_store(store);
        for item in &items {
            if guard.seen.iter().any(|known| known == &item.id) {
                continue;
            }
            push_seen(&mut guard, &item.id);
            changed = true;

            let Ok(event) = serde_json::from_str::<BusEvent>(&item.message) else {
                continue;
            };
            let (actor, name) = event.actor();
            if actor != Uuid::nil() && !name.is_empty() {
                update_profile(&mut guard, actor, name, item.time);
            }

            let processed = process_event(&mut guard, me, &account.username, event, item.time);
            if processed.changed {
                changed = true;
            }
            chat_events.extend(processed.chat);
            party_packets.extend(processed.party);
            outgoing.extend(processed.publish);
        }
        if changed {
            save_store(me, &guard);
        }
    }

    for event in chat_events {
        client.events.chat(event);
    }
    for packet in party_packets {
        crate::party::emit(packet);
    }
    for event in outgoing {
        publish_logged(me, &account.username, event).await;
    }

    Ok(())
}

fn process_event(
    store: &mut OfflineStore,
    me: Uuid,
    my_name: &str,
    event: BusEvent,
    at: i64,
) -> Processed {
    let mut out = Processed::default();
    let (from, _) = event.actor();

    match event {
        BusEvent::Profile { .. } | BusEvent::Status { .. } => {}

        BusEvent::FriendReq { to, id, .. } => {
            if from != me
                && to == me
                && !store.blocked.contains_key(&from)
                && !store.friends.contains_key(&from)
                && !store.incoming.values().any(|request| request.player == from)
            {
                store.incoming.insert(
                    id,
                    RequestRec {
                        id,
                        player: from,
                        created_at: time_from_secs(at),
                    },
                );
                out.changed = true;
                out.chat.push(ChatEvent::FriendRequestReceived {
                    account: me,
                    sender: from,
                });
            }
        }

        BusEvent::FriendAccept { to, req, .. } => {
            let target = if from == me {
                Some(to)
            } else if to == me {
                Some(from)
            } else {
                None
            };
            if let Some(target) = target
                && target != me
            {
                let had_outgoing_len = store.outgoing.len();
                store
                    .outgoing
                    .retain(|id, request| *id != req && request.player != target);
                store.incoming.retain(|_, request| request.player != target);
                let new_friend = !store.friends.contains_key(&target);
                if new_friend {
                    store.friends.insert(
                        target,
                        FriendRec {
                            since: time_from_secs(at),
                        },
                    );
                }
                if new_friend || store.outgoing.len() != had_outgoing_len {
                    out.changed = true;
                    out.chat.push(ChatEvent::RosterChanged);
                }
            }
        }

        BusEvent::FriendDecline { to, req, .. } => {
            if from != me && to == me {
                let before = store.outgoing.len();
                store
                    .outgoing
                    .retain(|id, request| *id != req && request.player != from);
                if store.outgoing.len() != before {
                    out.changed = true;
                    out.chat.push(ChatEvent::RosterChanged);
                }
            }
        }

        BusEvent::FriendCancel { to, req, .. } => {
            if from != me && to == me {
                let before = store.incoming.len();
                store
                    .incoming
                    .retain(|id, request| *id != req && request.player != from);
                if store.incoming.len() != before {
                    out.changed = true;
                    out.chat.push(ChatEvent::RosterChanged);
                }
            }
        }

        BusEvent::FriendRemove { to, .. } => {
            let target = if from == me {
                Some(to)
            } else if to == me {
                Some(from)
            } else {
                None
            };
            if let Some(target) = target
                && target != me
            {
                let removed = store.friends.remove(&target).is_some();
                if removed {
                    out.changed = true;
                    out.chat.push(ChatEvent::RosterChanged);
                }
                out.party.push(PartyPacket::FriendRemoved { player: target });
            }
        }

        BusEvent::Block { to, .. } => {
            if from == me {
                let target = to;
                if target != me {
                    store.blocked.entry(target).or_insert_with(|| BlockRec {
                        since: time_from_secs(at),
                    });
                    let removed_friend = store.friends.remove(&target).is_some();
                    let incoming_before = store.incoming.len();
                    let outgoing_before = store.outgoing.len();
                    store.incoming.retain(|_, request| request.player != target);
                    store.outgoing.retain(|_, request| request.player != target);
                    if removed_friend
                        || store.incoming.len() != incoming_before
                        || store.outgoing.len() != outgoing_before
                    {
                        out.changed = true;
                    }
                }
            } else if to == me {
                let target = from;
                let removed_friend = store.friends.remove(&target).is_some();
                let incoming_before = store.incoming.len();
                let outgoing_before = store.outgoing.len();
                store.incoming.retain(|_, request| request.player != target);
                store.outgoing.retain(|_, request| request.player != target);
                if removed_friend
                    || store.incoming.len() != incoming_before
                    || store.outgoing.len() != outgoing_before
                {
                    out.changed = true;
                    out.chat.push(ChatEvent::RosterChanged);
                }
            }
        }

        BusEvent::Unblock { to, .. } => {
            if from == me && store.blocked.remove(&to).is_some() {
                out.changed = true;
            }
        }

        BusEvent::GroupUpdate { group, .. } => {
            let gid = group.id;
            let contains_me = group.members.contains(&me);
            let kind = group.kind.clone();
            if contains_me {
                if let Some(existing) = store.groups.get_mut(&gid) {
                    let name_changed = existing.name != group.name;
                    existing.kind = kind;
                    existing.members = group.members.clone();
                    if name_changed {
                        existing.name = group.name.clone();
                        if let Some(name) = &existing.name {
                            out.chat.push(ChatEvent::GroupRenamed {
                                group_id: gid,
                                name: name.clone(),
                            });
                        }
                        out.changed = true;
                    }
                } else {
                    store.groups.insert(
                        gid,
                        GroupRec {
                            id: gid,
                            kind,
                            name: group.name,
                            members: group.members,
                            created_at: time_from_secs(at),
                            messages: Vec::new(),
                        },
                    );
                    out.changed = true;
                    out.chat
                        .push(ChatEvent::ConnectionChanged { connected: true });
                }
            } else if store.groups.remove(&gid).is_some() {
                out.changed = true;
                out.chat
                    .push(ChatEvent::ConnectionChanged { connected: true });
            }
        }

        BusEvent::Msg {
            group_id,
            message_id,
            sender,
            content,
            sent_at,
            ..
        } => {
            let mut pushed = false;
            // A DM can arrive before we ever saw its GroupUpdate (for example
            // when the recipient was offline and the group event expired from
            // the relay). The DM id is deterministic, so recreate it locally.
            if sender != me && !store.groups.contains_key(&group_id) && group_id == dm_group_id(me, sender) {
                store.groups.insert(
                    group_id,
                    GroupRec {
                        id: group_id,
                        kind: "dm".to_string(),
                        name: None,
                        members: vec![me, sender],
                        created_at: sent_at.with_timezone(&Utc),
                        messages: Vec::new(),
                    },
                );
                out.chat
                    .push(ChatEvent::ConnectionChanged { connected: true });
            }
            if let Some(group) = store.groups.get_mut(&group_id) {
                if (group.members.contains(&sender) || sender == me)
                    && !group.messages.iter().any(|message| message.id == message_id)
                {
                    group.messages.push(MessageRec {
                        id: message_id,
                        sender,
                        content: content.clone(),
                        sent_at: sent_at.with_timezone(&Utc),
                        edited_at: None,
                    });
                    pushed = true;
                }
            }
            if pushed {
                out.changed = true;
                if sender != me {
                    out.chat.push(ChatEvent::MessageReceived {
                        account: me,
                        group_id,
                        message_id,
                        sender,
                        content,
                        invite_id: None,
                        invite_status: None,
                    });
                }
            }
        }

        BusEvent::MsgEdit {
            group_id,
            message_id,
            content,
            edited_at,
            ..
        } => {
            let mut edited = false;
            if let Some(group) = store.groups.get_mut(&group_id)
                && let Some(message) = group
                    .messages
                    .iter_mut()
                    .find(|message| message.id == message_id)
            {
                message.content = content.clone();
                message.edited_at = Some(edited_at.with_timezone(&Utc));
                edited = true;
            }
            if edited {
                out.changed = true;
                if from != me {
                    out.chat.push(ChatEvent::MessageEdited {
                        group_id,
                        message_id,
                        content,
                        invite_status: None,
                    });
                }
            }
        }

        BusEvent::MsgDelete {
            group_id,
            message_id,
            ..
        } => {
            let mut deleted = false;
            if let Some(group) = store.groups.get_mut(&group_id) {
                let before = group.messages.len();
                group.messages.retain(|message| message.id != message_id);
                deleted = group.messages.len() != before;
            }
            if deleted {
                out.changed = true;
                if from != me {
                    out.chat.push(ChatEvent::MessageDeleted {
                        group_id,
                        message_id,
                    });
                }
            }
        }

        BusEvent::PartyInvite { invite, party, .. } => {
            if from != me
                && invite.sender == from
                && invite.recipient == me
                && invite.status == InviteStatus::Pending
                && invite.expires_at > Utc::now()
                && !store.blocked.contains_key(&from)
                && !store.party_incoming.contains_key(&invite.id)
            {
                store.party_incoming.insert(
                    invite.id,
                    InviteRec {
                        invite: invite.clone(),
                        party: Some(party),
                    },
                );
                out.changed = true;
                out.party.push(PartyPacket::PartyInviteReceived { invite });
            }
        }

        BusEvent::PartyUpdate { party, at, .. } => {
            let contains_me = party.members.iter().any(|member| member.player == me);
            if contains_me {
                let rec = party_rec_from(&party, at);
                let apply = store
                    .party
                    .as_ref()
                    .is_none_or(|current| at >= current.updated_at);
                if apply {
                    store.party = Some(rec.clone());
                    out.changed = true;
                    let view = party_view(store, me, &rec, now_secs());
                    out.party.push(PartyPacket::PartyUpdated { party: view });
                }
            } else if let Some(current) = &store.party
                && current.id == party.id
                && at >= current.updated_at
            {
                store.party = None;
                out.changed = true;
                out.party.push(PartyPacket::PartyLeft {
                    party_id: party.id,
                    reason: LeftReason::Other,
                });
            }
        }

        BusEvent::PartyJoin {
            invite_id,
            party_id,
            joined_at,
            ..
        } => {
            if from != me
                && let Some(current) = store.party.clone()
                && current.id == party_id
                && current.leader == me
            {
                let invited = store.party_outgoing.get(&invite_id).is_some_and(|rec| {
                    rec.invite.party_id == party_id
                        && rec.invite.recipient == from
                        && rec.invite.status == InviteStatus::Pending
                });
                if !invited {
                    // The invite was cancelled, already used, or never existed.
                } else if !current.members.iter().any(|member| member.player == from)
                    && current.members.len() < MAX_PARTY_SIZE
                {
                    if let Some(rec) = store.party.as_mut() {
                        rec.members.push(PartyMemberRec {
                            player: from,
                            joined_at,
                        });
                        rec.updated_at = at;
                    }
                    store.party_outgoing.retain(|id, invite| {
                        *id != invite_id && invite.invite.recipient != from
                    });
                    let view = store
                        .party
                        .as_ref()
                        .map(|rec| party_view(store, me, rec, now_secs()));
                    out.changed = true;
                    if let Some(party) = view {
                        out.party.push(PartyPacket::PartyUpdated {
                            party: party.clone(),
                        });
                        out.publish.push(BusEvent::PartyUpdate {
                            from: me,
                            name: my_name.to_string(),
                            party,
                            at,
                        });
                    }
                    out.publish.push(BusEvent::PartyInviteUpdate {
                        from: me,
                        name: my_name.to_string(),
                        invite_id,
                        status: InviteStatus::Accepted,
                    });
                    out.party.push(PartyPacket::PartyInviteUpdated {
                        invite_id,
                        status: InviteStatus::Accepted,
                    });
                } else if let Some(party) = store
                    .party
                    .as_ref()
                    .map(|rec| party_view(store, me, rec, now_secs()))
                {
                    out.publish.push(BusEvent::PartyUpdate {
                        from: me,
                        name: my_name.to_string(),
                        party,
                        at,
                    });
                    out.publish.push(BusEvent::PartyInviteUpdate {
                        from: me,
                        name: my_name.to_string(),
                        invite_id,
                        status: InviteStatus::Declined,
                    });
                }
            }
        }

        BusEvent::PartyInviteUpdate {
            invite_id, status, ..
        } => {
            let removed_in = store.party_incoming.remove(&invite_id).is_some();
            let removed_out = store.party_outgoing.remove(&invite_id).is_some();
            if removed_in || removed_out {
                out.changed = true;
                out.party
                    .push(PartyPacket::PartyInviteUpdated { invite_id, status });
            }
        }

        BusEvent::PartyLeft {
            party_id,
            player,
            reason,
            ..
        } => {
            if let Some(current) = store.party.clone()
                && current.id == party_id
            {
                if player == me {
                    store.party = None;
                    out.changed = true;
                    out.party.push(PartyPacket::PartyLeft { party_id, reason });
                } else if current.members.iter().any(|member| member.player == player) {
                    if let Some(rec) = store.party.as_mut() {
                        rec.members.retain(|member| member.player != player);
                        if rec.leader == player
                            && let Some(next) = rec.members.first()
                        {
                            rec.leader = next.player;
                        }
                        rec.updated_at = at;
                    }
                    let view = store
                        .party
                        .as_ref()
                        .map(|rec| party_view(store, me, rec, now_secs()));
                    out.changed = true;
                    if let Some(party) = view {
                        out.party.push(PartyPacket::PartyUpdated { party });
                    }
                }
            }
        }

        BusEvent::PartyDisband { party_id, .. } => {
            if store
                .party
                .as_ref()
                .is_some_and(|current| current.id == party_id)
            {
                store.party = None;
                out.changed = true;
                out.party.push(PartyPacket::PartyLeft {
                    party_id,
                    reason: LeftReason::Disbanded,
                });
            }
        }
    }

    out
}

// ---------------------------------------------------------------------------
// Groups and messages
// ---------------------------------------------------------------------------

pub(crate) async fn groups_page(
    account: &MinecraftAccount,
    cursor: Option<&str>,
    limit: u64,
) -> Result<CursorPage<GroupSummary>, PlusError> {
    let store = store_for(account.id);
    let guard = lock_store(&store);
    let mut groups: Vec<&GroupRec> = guard.groups.values().collect();
    groups.sort_by(|a, b| {
        group_activity(b)
            .cmp(&group_activity(a))
            .then_with(|| a.id.cmp(&b.id))
    });
    let offset = cursor.and_then(|value| value.parse::<usize>().ok()).unwrap_or(0);
    let limit = limit.clamp(1, MAX_CURSOR_PAGE_SIZE) as usize;
    let items: Vec<GroupSummary> = groups
        .iter()
        .skip(offset)
        .take(limit)
        .map(|group| group_summary(group))
        .collect();
    let next = offset + items.len();
    Ok(CursorPage {
        items,
        cursor: (next < groups.len()).then(|| next.to_string()),
    })
}

pub(crate) async fn open_direct_message(
    account: &MinecraftAccount,
    player: Uuid,
) -> Result<GroupSummary, PlusError> {
    let me = account.id;
    if player == me {
        return Err(err(400, "You cannot open a direct message with yourself"));
    }
    let id = dm_group_id(me, player);
    let store = store_for(me);
    let (summary, event) = {
        let mut guard = lock_store(&store);
        if !guard.groups.contains_key(&id) {
            guard.groups.insert(
                id,
                GroupRec {
                    id,
                    kind: "dm".to_string(),
                    name: None,
                    members: vec![me, player],
                    created_at: Utc::now(),
                    messages: Vec::new(),
                },
            );
            save_store(me, &guard);
        } else if let Some(group) = guard.groups.get_mut(&id)
            && !group.members.contains(&me)
        {
            group.members.push(me);
            save_store(me, &guard);
        }
        let summary = group_summary(guard.groups.get(&id).expect("group just ensured"));
        let wire = wire_group(guard.groups.get(&id).expect("group just ensured"));
        (
            summary,
            BusEvent::GroupUpdate {
                from: me,
                name: account.username.clone(),
                group: wire,
            },
        )
    };
    publish_logged(me, &account.username, event).await;
    Ok(summary)
}

pub(crate) async fn create_group(
    account: &MinecraftAccount,
    name: &str,
    members: &[Uuid],
) -> Result<GroupSummary, PlusError> {
    let me = account.id;
    let store = store_for(me);
    let (summary, event, save) = {
        let mut guard = lock_store(&store);
        let id = random_group_id(&guard);
        let mut unique = vec![me];
        for member in members {
            if !unique.contains(member) {
                unique.push(*member);
            }
        }
        let trimmed = name.trim();
        let title = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.chars().take(64).collect::<String>())
        };
        let group = GroupRec {
            id,
            kind: "group".to_string(),
            name: title,
            members: unique,
            created_at: Utc::now(),
            messages: Vec::new(),
        };
        let summary = group_summary(&group);
        let wire = wire_group(&group);
        guard.groups.insert(id, group);
        (
            summary,
            BusEvent::GroupUpdate {
                from: me,
                name: account.username.clone(),
                group: wire,
            },
            true,
        )
    };
    if save {
        let guard = lock_store(&store);
        save_store(me, &guard);
    }
    publish_logged(me, &account.username, event).await;
    Ok(summary)
}

pub(crate) async fn rename_group(
    account: &MinecraftAccount,
    group_id: i32,
    name: &str,
) -> Result<(), PlusError> {
    let me = account.id;
    let store = store_for(me);
    let event = {
        let mut guard = lock_store(&store);
        let group = guard
            .groups
            .get_mut(&group_id)
            .filter(|group| group.members.contains(&me))
            .ok_or_else(|| err(404, "Conversation not found"))?;
        let trimmed = name.trim();
        group.name = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.chars().take(64).collect::<String>())
        };
        let wire = wire_group(group);
        save_store(me, &guard);
        BusEvent::GroupUpdate {
            from: me,
            name: account.username.clone(),
            group: wire,
        }
    };
    publish_logged(me, &account.username, event).await;
    Ok(())
}

pub(crate) async fn add_member(
    account: &MinecraftAccount,
    group_id: i32,
    player: Uuid,
) -> Result<(), PlusError> {
    let me = account.id;
    let store = store_for(me);
    let event = {
        let mut guard = lock_store(&store);
        let group = guard
            .groups
            .get_mut(&group_id)
            .filter(|group| group.members.contains(&me))
            .ok_or_else(|| err(404, "Conversation not found"))?;
        if !group.members.contains(&player) {
            group.members.push(player);
        }
        let wire = wire_group(group);
        save_store(me, &guard);
        BusEvent::GroupUpdate {
            from: me,
            name: account.username.clone(),
            group: wire,
        }
    };
    publish_logged(me, &account.username, event).await;
    Ok(())
}

pub(crate) async fn remove_member(
    account: &MinecraftAccount,
    group_id: i32,
    player: Uuid,
) -> Result<(), PlusError> {
    let me = account.id;
    let store = store_for(me);
    let event = {
        let mut guard = lock_store(&store);
        let group = guard
            .groups
            .get_mut(&group_id)
            .filter(|group| group.members.contains(&me))
            .ok_or_else(|| err(404, "Conversation not found"))?;
        group.members.retain(|member| *member != player);
        let wire = wire_group(group);
        let empty = group.members.is_empty();
        if empty || player == me {
            guard.groups.remove(&group_id);
        }
        save_store(me, &guard);
        BusEvent::GroupUpdate {
            from: me,
            name: account.username.clone(),
            group: wire,
        }
    };
    publish_logged(me, &account.username, event).await;
    Ok(())
}

pub(crate) async fn messages(
    account: &MinecraftAccount,
    group_id: i32,
    before: Option<i64>,
    limit: Option<u64>,
) -> Result<Vec<GroupMessage>, PlusError> {
    let store = store_for(account.id);
    let guard = lock_store(&store);
    let group = guard
        .groups
        .get(&group_id)
        .filter(|group| group.members.contains(&account.id))
        .ok_or_else(|| err(403, "You are not a member of that conversation"))?;
    let limit = limit.unwrap_or(50).clamp(1, MAX_PAGE_SIZE) as usize;
    let mut list: Vec<&MessageRec> = group
        .messages
        .iter()
        .filter(|message| before.is_none_or(|before| message.id < before))
        .collect();
    if list.len() > limit {
        list.drain(..list.len() - limit);
    }
    Ok(list.into_iter().map(to_message).collect())
}

pub(crate) async fn send_message(
    account: &MinecraftAccount,
    group_id: i32,
    content: &str,
    _idempotency_key: Uuid,
) -> Result<GroupMessage, PlusError> {
    let me = account.id;
    let content: String = content.chars().take(crate::models::MAX_MESSAGE_LENGTH).collect();
    if content.trim().is_empty() {
        return Err(err(400, "Message cannot be empty"));
    }
    let store = store_for(me);
    let (message_id, message, event) = {
        let mut guard = lock_store(&store);
        if !guard
            .groups
            .get(&group_id)
            .is_some_and(|group| group.members.contains(&me))
        {
            return Err(err(403, "You are not a member of that conversation"));
        }
        let message_id = random_message_id(&mut guard);
        let now = Utc::now();
        let rec = MessageRec {
            id: message_id,
            sender: me,
            content: content.clone(),
            sent_at: now,
            edited_at: None,
        };
        if let Some(group) = guard.groups.get_mut(&group_id) {
            group.messages.push(rec.clone());
        }
        save_store(me, &guard);
        let message = to_message(&rec);
        (
            message_id,
            message,
            BusEvent::Msg {
                from: me,
                name: account.username.clone(),
                group_id,
                message_id,
                sender: me,
                content,
                sent_at: fixed(now),
            },
        )
    };
    if let Err(err) = publish(me, &account.username, event).await {
        let mut guard = lock_store(&store);
        if let Some(group) = guard.groups.get_mut(&group_id) {
            group.messages.retain(|message| message.id != message_id);
        }
        save_store(me, &guard);
        return Err(err);
    }
    Ok(message)
}

pub(crate) async fn edit_message(
    account: &MinecraftAccount,
    group_id: i32,
    message_id: i64,
    content: &str,
) -> Result<GroupMessage, PlusError> {
    let me = account.id;
    let content: String = content.chars().take(crate::models::MAX_MESSAGE_LENGTH).collect();
    if content.trim().is_empty() {
        return Err(err(400, "Message cannot be empty"));
    }
    let store = store_for(me);
    let (message, previous, event) = {
        let mut guard = lock_store(&store);
        let group = guard
            .groups
            .get_mut(&group_id)
            .filter(|group| group.members.contains(&me))
            .ok_or_else(|| err(403, "You are not a member of that conversation"))?;
        let message = group
            .messages
            .iter_mut()
            .find(|message| message.id == message_id)
            .ok_or_else(|| err(404, "Message not found"))?;
        if message.sender != me {
            return Err(err(403, "You can only edit your own messages"));
        }
        let previous = (message.content.clone(), message.edited_at);
        let now = Utc::now();
        message.content = content.clone();
        message.edited_at = Some(now);
        let result = to_message(message);
        save_store(me, &guard);
        (
            result,
            previous,
            BusEvent::MsgEdit {
                from: me,
                name: account.username.clone(),
                group_id,
                message_id,
                content,
                edited_at: fixed(now),
            },
        )
    };
    if let Err(err) = publish(me, &account.username, event).await {
        let mut guard = lock_store(&store);
        if let Some(message) = guard
            .groups
            .get_mut(&group_id)
            .and_then(|group| group.messages.iter_mut().find(|m| m.id == message_id))
        {
            message.content = previous.0;
            message.edited_at = previous.1;
        }
        save_store(me, &guard);
        return Err(err);
    }
    Ok(message)
}

pub(crate) async fn delete_message(
    account: &MinecraftAccount,
    group_id: i32,
    message_id: i64,
) -> Result<(), PlusError> {
    let me = account.id;
    let store = store_for(me);
    let (index, removed, event) = {
        let mut guard = lock_store(&store);
        let group = guard
            .groups
            .get_mut(&group_id)
            .filter(|group| group.members.contains(&me))
            .ok_or_else(|| err(403, "You are not a member of that conversation"))?;
        let Some(index) = group
            .messages
            .iter()
            .position(|message| message.id == message_id)
        else {
            return Err(err(404, "Message not found"));
        };
        if group.messages[index].sender != me {
            return Err(err(403, "You can only delete your own messages"));
        }
        let removed = group.messages.remove(index);
        save_store(me, &guard);
        (
            index,
            removed,
            BusEvent::MsgDelete {
                from: me,
                name: account.username.clone(),
                group_id,
                message_id,
            },
        )
    };
    if let Err(err) = publish(me, &account.username, event).await {
        let mut guard = lock_store(&store);
        if let Some(group) = guard.groups.get_mut(&group_id) {
            let at = index.min(group.messages.len());
            group.messages.insert(at, removed);
        }
        save_store(me, &guard);
        return Err(err);
    }
    Ok(())
}

pub(crate) async fn mark_read(
    _account: &MinecraftAccount,
    _group_id: i32,
    _message_id: i64,
) -> Result<(), PlusError> {
    Ok(())
}

// ---------------------------------------------------------------------------
// Friends, requests, blocks, status, profiles
// ---------------------------------------------------------------------------

pub(crate) async fn friends(account: &MinecraftAccount) -> Result<Vec<Friend>, PlusError> {
    let store = store_for(account.id);
    let guard = lock_store(&store);
    let now = now_secs();
    Ok(guard
        .friends
        .iter()
        .map(|(player, rec)| Friend {
            player: *player,
            kind: RelationshipKind::Friend,
            since: fixed(rec.since),
            online: profile_online(&guard, *player, now),
        })
        .collect())
}

pub(crate) async fn remove_friend(
    account: &MinecraftAccount,
    player: Uuid,
) -> Result<(), PlusError> {
    let me = account.id;
    let store = store_for(me);
    {
        let mut guard = lock_store(&store);
        guard.friends.remove(&player);
        save_store(me, &guard);
    }
    publish_logged(
        me,
        &account.username,
        BusEvent::FriendRemove {
            from: me,
            name: account.username.clone(),
            to: player,
        },
    )
    .await;
    Ok(())
}

fn requests_from(store: &BTreeMap<i32, RequestRec>) -> Vec<FriendRequest> {
    let mut list: Vec<FriendRequest> = store
        .values()
        .map(|request| FriendRequest {
            id: request.id,
            player: request.player,
            created_at: fixed(request.created_at),
        })
        .collect();
    list.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    list
}

pub(crate) async fn incoming_requests(
    account: &MinecraftAccount,
) -> Result<Vec<FriendRequest>, PlusError> {
    let store = store_for(account.id);
    let guard = lock_store(&store);
    Ok(requests_from(&guard.incoming))
}

pub(crate) async fn outgoing_requests(
    account: &MinecraftAccount,
) -> Result<Vec<FriendRequest>, PlusError> {
    let store = store_for(account.id);
    let guard = lock_store(&store);
    Ok(requests_from(&guard.outgoing))
}

pub(crate) async fn send_friend_request(
    account: &MinecraftAccount,
    player: Uuid,
) -> Result<Option<FriendRequest>, PlusError> {
    let me = account.id;
    if player == me {
        return Err(err(400, "You cannot add yourself as a friend"));
    }
    if player == Uuid::nil() {
        return Err(err(400, "Unknown player"));
    }
    let store = store_for(me);
    let (request, event) = {
        let mut guard = lock_store(&store);
        if guard.blocked.contains_key(&player) {
            return Err(err(403, "Unblock that player first"));
        }
        if guard.friends.contains_key(&player) {
            return Err(err(409, "You are already friends"));
        }
        if let Some(existing) = guard
            .outgoing
            .values()
            .find(|request| request.player == player)
        {
            return Ok(Some(FriendRequest {
                id: existing.id,
                player: existing.player,
                created_at: fixed(existing.created_at),
            }));
        }
        if guard.incoming.values().any(|request| request.player == player) {
            return Err(err(409, "That player already sent you a friend request"));
        }
        let id = random_id(&guard);
        let rec = RequestRec {
            id,
            player,
            created_at: Utc::now(),
        };
        let request = FriendRequest {
            id,
            player,
            created_at: fixed(rec.created_at),
        };
        guard.outgoing.insert(id, rec);
        save_store(me, &guard);
        (
            request,
            BusEvent::FriendReq {
                from: me,
                name: account.username.clone(),
                id,
                to: player,
            },
        )
    };
    publish(me, &account.username, event).await?;
    Ok(Some(request))
}

pub(crate) async fn accept_request(
    account: &MinecraftAccount,
    request_id: i32,
) -> Result<(), PlusError> {
    let me = account.id;
    let store = store_for(me);
    let event = {
        let mut guard = lock_store(&store);
        let request = guard
            .incoming
            .remove(&request_id)
            .ok_or_else(|| err(404, "Friend request not found"))?;
        let player = request.player;
        guard
            .outgoing
            .retain(|_, outgoing| outgoing.player != player);
        guard.friends.entry(player).or_insert_with(|| FriendRec {
            since: Utc::now(),
        });
        save_store(me, &guard);
        BusEvent::FriendAccept {
            from: me,
            name: account.username.clone(),
            to: player,
            req: request_id,
        }
    };
    publish_logged(me, &account.username, event).await;
    Ok(())
}

pub(crate) async fn decline_request(
    account: &MinecraftAccount,
    request_id: i32,
) -> Result<(), PlusError> {
    let me = account.id;
    let store = store_for(me);
    let event = {
        let mut guard = lock_store(&store);
        let Some(request) = guard.incoming.remove(&request_id) else {
            return Ok(());
        };
        save_store(me, &guard);
        BusEvent::FriendDecline {
            from: me,
            name: account.username.clone(),
            to: request.player,
            req: request_id,
        }
    };
    publish_logged(me, &account.username, event).await;
    Ok(())
}

pub(crate) async fn cancel_request(
    account: &MinecraftAccount,
    request_id: i32,
) -> Result<(), PlusError> {
    let me = account.id;
    let store = store_for(me);
    let event = {
        let mut guard = lock_store(&store);
        let Some(request) = guard.outgoing.remove(&request_id) else {
            return Ok(());
        };
        save_store(me, &guard);
        BusEvent::FriendCancel {
            from: me,
            name: account.username.clone(),
            to: request.player,
            req: request_id,
        }
    };
    publish_logged(me, &account.username, event).await;
    Ok(())
}

pub(crate) async fn blocked(account: &MinecraftAccount) -> Result<Vec<BlockedPlayer>, PlusError> {
    let store = store_for(account.id);
    let guard = lock_store(&store);
    Ok(guard
        .blocked
        .iter()
        .map(|(player, rec)| BlockedPlayer {
            player: *player,
            since: fixed(rec.since),
        })
        .collect())
}

pub(crate) async fn block(account: &MinecraftAccount, player: Uuid) -> Result<(), PlusError> {
    let me = account.id;
    if player == me {
        return Err(err(400, "You cannot block yourself"));
    }
    let store = store_for(me);
    {
        let mut guard = lock_store(&store);
        guard
            .blocked
            .entry(player)
            .or_insert_with(|| BlockRec {
                since: Utc::now(),
            });
        guard.friends.remove(&player);
        guard.incoming.retain(|_, request| request.player != player);
        guard.outgoing.retain(|_, request| request.player != player);
        save_store(me, &guard);
    }
    publish_logged(
        me,
        &account.username,
        BusEvent::Block {
            from: me,
            name: account.username.clone(),
            to: player,
        },
    )
    .await;
    Ok(())
}

pub(crate) async fn unblock(account: &MinecraftAccount, player: Uuid) -> Result<(), PlusError> {
    let me = account.id;
    let store = store_for(me);
    {
        let mut guard = lock_store(&store);
        guard.blocked.remove(&player);
        save_store(me, &guard);
    }
    publish_logged(
        me,
        &account.username,
        BusEvent::Unblock {
            from: me,
            name: account.username.clone(),
            to: player,
        },
    )
    .await;
    Ok(())
}

pub(crate) async fn special_chat(
    _account: &MinecraftAccount,
) -> Result<SpecialChatStatus, PlusError> {
    Ok(SpecialChatStatus::default())
}

pub(crate) async fn status(account: &MinecraftAccount) -> Result<PlayerStatus, PlusError> {
    let store = store_for(account.id);
    let guard = lock_store(&store);
    Ok(if guard.status == "offline" {
        PlayerStatus::Offline
    } else {
        PlayerStatus::Online
    })
}

pub(crate) async fn set_status(
    account: &MinecraftAccount,
    status: PlayerStatus,
) -> Result<(), PlusError> {
    let store = store_for(account.id);
    let mut guard = lock_store(&store);
    guard.status = match status {
        PlayerStatus::Offline => "offline".to_string(),
        PlayerStatus::Online => "online".to_string(),
    };
    save_store(account.id, &guard);
    Ok(())
}

pub(crate) async fn resolve_players(
    account: &MinecraftAccount,
    ids: &[Uuid],
) -> Result<Vec<ResolvedPlayer>, PlusError> {
    let store = store_for(account.id);
    let guard = lock_store(&store);
    let mut resolved = Vec::new();
    for id in ids {
        if *id == account.id {
            resolved.push(ResolvedPlayer {
                id: *id,
                username: account.username.clone(),
            });
        } else if let Some(profile) = guard.profiles.get(id)
            && !profile.name.is_empty()
        {
            resolved.push(ResolvedPlayer {
                id: *id,
                username: profile.name.clone(),
            });
        }
    }
    Ok(resolved)
}

pub(crate) async fn lookup_username(
    account: &MinecraftAccount,
    username: &str,
) -> Result<Option<Uuid>, PlusError> {
    let username = username.trim();
    if username.is_empty() {
        return Ok(None);
    }
    let store = store_for(account.id);
    let guard = lock_store(&store);
    if let Some((id, _)) = guard
        .profiles
        .iter()
        .find(|(_, profile)| profile.name.eq_ignore_ascii_case(username))
    {
        return Ok(Some(*id));
    }
    drop(guard);
    if oneclient_auth::validate_offline_username(username).is_ok() {
        Ok(Some(oneclient_auth::offline_uuid(username)))
    } else {
        Ok(None)
    }
}

// ---------------------------------------------------------------------------
// Parties
// ---------------------------------------------------------------------------

fn expire_invites(guard: &mut OfflineStore, now: DateTime<Utc>) {
    guard
        .party_incoming
        .retain(|_, invite| invite.invite.expires_at > now);
    guard
        .party_outgoing
        .retain(|_, invite| invite.invite.expires_at > now);
}

pub(crate) async fn party_current(
    account: &MinecraftAccount,
) -> Result<Option<Party>, PlusError> {
    let store = store_for(account.id);
    let mut guard = lock_store(&store);
    let now = Utc::now();
    let before_in = guard.party_incoming.len();
    let before_out = guard.party_outgoing.len();
    expire_invites(&mut guard, now);
    let changed = guard.party_incoming.len() != before_in || guard.party_outgoing.len() != before_out;
    let party = guard
        .party
        .as_ref()
        .map(|rec| party_view(&guard, account.id, rec, now.timestamp()));
    if changed {
        save_store(account.id, &guard);
    }
    Ok(party)
}

pub(crate) async fn party_create(account: &MinecraftAccount) -> Result<Party, PlusError> {
    let me = account.id;
    let store = store_for(me);
    let (party, event) = {
        let mut guard = lock_store(&store);
        if guard.party.is_some() {
            return Err(err(409, "You are already in a party"));
        }
        let now = Utc::now();
        let rec = PartyRec {
            id: Uuid::new_v4(),
            leader: me,
            invite_policy: "leader".to_string(),
            chat_group_id: None,
            members: vec![PartyMemberRec {
                player: me,
                joined_at: now,
            }],
            updated_at: now.timestamp(),
        };
        let party = party_view(&guard, me, &rec, now.timestamp());
        guard.party = Some(rec);
        save_store(me, &guard);
        (
            party.clone(),
            BusEvent::PartyUpdate {
                from: me,
                name: account.username.clone(),
                party,
                at: now.timestamp(),
            },
        )
    };
    publish(me, &account.username, event).await?;
    Ok(party)
}

pub(crate) async fn party_leave(account: &MinecraftAccount) -> Result<(), PlusError> {
    let me = account.id;
    let store = store_for(me);
    let event = {
        let mut guard = lock_store(&store);
        let Some(rec) = guard.party.take() else {
            return Ok(());
        };
        save_store(me, &guard);
        if rec.leader == me {
            BusEvent::PartyDisband {
                from: me,
                name: account.username.clone(),
                party_id: rec.id,
            }
        } else {
            BusEvent::PartyLeft {
                from: me,
                name: account.username.clone(),
                party_id: rec.id,
                player: me,
                reason: LeftReason::Left,
            }
        }
    };
    publish_logged(me, &account.username, event).await;
    Ok(())
}

pub(crate) async fn party_disband(account: &MinecraftAccount) -> Result<(), PlusError> {
    let me = account.id;
    let store = store_for(me);
    let event = {
        let mut guard = lock_store(&store);
        let Some(rec) = guard.party.take() else {
            return Ok(());
        };
        save_store(me, &guard);
        BusEvent::PartyDisband {
            from: me,
            name: account.username.clone(),
            party_id: rec.id,
        }
    };
    publish_logged(me, &account.username, event).await;
    Ok(())
}

pub(crate) async fn party_transfer_leader(
    account: &MinecraftAccount,
    player: Uuid,
) -> Result<Party, PlusError> {
    let me = account.id;
    let store = store_for(me);
    let (party, event) = {
        let mut guard = lock_store(&store);
        let rec = guard
            .party
            .as_mut()
            .ok_or_else(|| err(404, "You are not in a party"))?;
        if rec.leader != me {
            return Err(err(403, "Only the party leader can promote someone"));
        }
        if rec.leader == player || !rec.members.iter().any(|member| member.player == player) {
            return Err(err(400, "That player is not in your party"));
        }
        rec.leader = player;
        let now = now_secs();
        rec.updated_at = now;
        let rec = rec.clone();
        let party = party_view(&guard, me, &rec, now);
        save_store(me, &guard);
        (
            party.clone(),
            BusEvent::PartyUpdate {
                from: me,
                name: account.username.clone(),
                party,
                at: now,
            },
        )
    };
    publish_logged(me, &account.username, event).await;
    Ok(party)
}

pub(crate) async fn party_kick(
    account: &MinecraftAccount,
    player: Uuid,
) -> Result<(), PlusError> {
    let me = account.id;
    let store = store_for(me);
    let (event, party) = {
        let mut guard = lock_store(&store);
        let rec = guard
            .party
            .as_mut()
            .ok_or_else(|| err(404, "You are not in a party"))?;
        if rec.leader != me {
            return Err(err(403, "Only the party leader can kick members"));
        }
        if player == me || !rec.members.iter().any(|member| member.player == player) {
            return Err(err(400, "That player is not in your party"));
        }
        rec.members.retain(|member| member.player != player);
        let now = now_secs();
        rec.updated_at = now;
        let rec = rec.clone();
        let party = party_view(&guard, me, &rec, now);
        save_store(me, &guard);
        (
            BusEvent::PartyLeft {
                from: me,
                name: account.username.clone(),
                party_id: rec.id,
                player,
                reason: LeftReason::Kicked,
            },
            party,
        )
    };
    crate::party::emit(PartyPacket::PartyUpdated { party });
    publish_logged(me, &account.username, event).await;
    Ok(())
}

pub(crate) async fn party_invite(
    account: &MinecraftAccount,
    player: Uuid,
) -> Result<PartyInvite, PlusError> {
    let me = account.id;
    if player == me {
        return Err(err(400, "You cannot invite yourself"));
    }
    let store = store_for(me);
    let (invite, event) = {
        let mut guard = lock_store(&store);
        let now = Utc::now();
        expire_invites(&mut guard, now);
        let rec = guard
            .party
            .clone()
            .ok_or_else(|| err(404, "You are not in a party"))?;
        if rec.members.iter().any(|member| member.player == player) {
            return Err(err(409, "That player is already in your party"));
        }
        if rec.members.len() >= MAX_PARTY_SIZE {
            return Err(err(409, "Your party is full"));
        }
        if let Some(existing) = guard.party_outgoing.values().find(|stored| {
            stored.invite.party_id == rec.id
                && stored.invite.recipient == player
                && stored.invite.status == InviteStatus::Pending
        }) {
            return Ok(existing.invite.clone());
        }
        let invite = PartyInvite {
            id: Uuid::new_v4(),
            party_id: rec.id,
            sender: me,
            recipient: player,
            status: InviteStatus::Pending,
            created_at: now,
            expires_at: now + chrono::Duration::seconds(INVITE_TTL_SECS),
            party_size: rec.members.len(),
        };
        let party = party_view(&guard, me, &rec, now.timestamp());
        guard.party_outgoing.insert(
            invite.id,
            InviteRec {
                invite: invite.clone(),
                party: Some(party.clone()),
            },
        );
        save_store(me, &guard);
        (
            invite.clone(),
            BusEvent::PartyInvite {
                from: me,
                name: account.username.clone(),
                invite,
                party,
            },
        )
    };
    publish(me, &account.username, event).await?;
    Ok(invite)
}

pub(crate) async fn party_incoming(
    account: &MinecraftAccount,
) -> Result<Vec<PartyInvite>, PlusError> {
    let store = store_for(account.id);
    let mut guard = lock_store(&store);
    let now = Utc::now();
    expire_invites(&mut guard, now);
    let mut invites: Vec<PartyInvite> = guard
        .party_incoming
        .values()
        .filter(|rec| rec.invite.status == InviteStatus::Pending && rec.invite.expires_at > now)
        .map(|rec| rec.invite.clone())
        .collect();
    invites.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    Ok(invites)
}

pub(crate) async fn party_outgoing(
    account: &MinecraftAccount,
) -> Result<Vec<PartyInvite>, PlusError> {
    let store = store_for(account.id);
    let mut guard = lock_store(&store);
    let now = Utc::now();
    expire_invites(&mut guard, now);
    let mut invites: Vec<PartyInvite> = guard
        .party_outgoing
        .values()
        .filter(|rec| rec.invite.status == InviteStatus::Pending && rec.invite.expires_at > now)
        .map(|rec| rec.invite.clone())
        .collect();
    invites.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    Ok(invites)
}

pub(crate) async fn party_accept(
    account: &MinecraftAccount,
    invite_id: Uuid,
    leave_current: bool,
) -> Result<Party, PlusError> {
    let me = account.id;
    let store = store_for(me);
    let (party, join_event, leave_events) = {
        let mut guard = lock_store(&store);
        let now = Utc::now();
        expire_invites(&mut guard, now);
        let rec = guard
            .party_incoming
            .remove(&invite_id)
            .ok_or_else(|| err(404, "Party invite not found or expired"))?;
        if rec.invite.status != InviteStatus::Pending || rec.invite.expires_at <= now {
            return Err(err(404, "Party invite not found or expired"));
        }
        if guard.party.is_some() && !leave_current {
            return Err(err(409, "You are already in a party"));
        }

        let mut leave_events = Vec::new();
        if let Some(old) = guard.party.take() {
            if old.id == rec.invite.party_id && !leave_current {
                return Err(err(409, "You are already in that party"));
            }
            if old.leader == me {
                leave_events.push(BusEvent::PartyDisband {
                    from: me,
                    name: account.username.clone(),
                    party_id: old.id,
                });
            } else {
                leave_events.push(BusEvent::PartyLeft {
                    from: me,
                    name: account.username.clone(),
                    party_id: old.id,
                    player: me,
                    reason: LeftReason::Left,
                });
            }
        }

        let mut wire = rec.party.unwrap_or_else(|| Party {
            id: rec.invite.party_id,
            leader: rec.invite.sender,
            settings: PartySettings {
                invite_policy: InvitePolicy::Leader,
            },
            chat_group_id: None,
            members: Vec::new(),
        });
        wire.id = rec.invite.party_id;
        if wire.leader == Uuid::nil() {
            wire.leader = rec.invite.sender;
        }
        if !wire.members.iter().any(|member| member.player == me) {
            wire.members.push(PartyMember {
                player: me,
                joined_at: now,
                online: true,
                state: None,
            });
        }
        let mut new_rec = party_rec_from(&wire, now.timestamp());
        new_rec.updated_at = now.timestamp();
        let party = party_view(&guard, me, &new_rec, now.timestamp());
        guard.party = Some(new_rec);
        save_store(me, &guard);
        (
            party,
            BusEvent::PartyJoin {
                from: me,
                name: account.username.clone(),
                invite_id,
                party_id: rec.invite.party_id,
                joined_at: now,
            },
            leave_events,
        )
    };
    for event in leave_events {
        publish_logged(me, &account.username, event).await;
    }
    publish_logged(me, &account.username, join_event).await;
    Ok(party)
}

pub(crate) async fn party_decline(
    account: &MinecraftAccount,
    invite_id: Uuid,
) -> Result<(), PlusError> {
    let me = account.id;
    let store = store_for(me);
    let event = {
        let mut guard = lock_store(&store);
        let removed = guard.party_incoming.remove(&invite_id).is_some();
        if !removed {
            return Ok(());
        }
        save_store(me, &guard);
        BusEvent::PartyInviteUpdate {
            from: me,
            name: account.username.clone(),
            invite_id,
            status: InviteStatus::Declined,
        }
    };
    publish_logged(me, &account.username, event).await;
    Ok(())
}

pub(crate) async fn party_cancel_invite(
    account: &MinecraftAccount,
    invite_id: Uuid,
) -> Result<(), PlusError> {
    let me = account.id;
    let store = store_for(me);
    let event = {
        let mut guard = lock_store(&store);
        let removed = guard.party_outgoing.remove(&invite_id).is_some();
        if !removed {
            return Ok(());
        }
        save_store(me, &guard);
        BusEvent::PartyInviteUpdate {
            from: me,
            name: account.username.clone(),
            invite_id,
            status: InviteStatus::Cancelled,
        }
    };
    publish_logged(me, &account.username, event).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dm_ids_are_deterministic_and_order_independent() {
        let a = Uuid::from_u128(1);
        let b = Uuid::from_u128(2);
        assert_eq!(dm_group_id(a, b), dm_group_id(b, a));
        assert_ne!(dm_group_id(a, b), 0);
    }

    #[test]
    fn friend_request_round_trip_through_bus_event_json() {
        let event = BusEvent::FriendReq {
            from: Uuid::from_u128(1),
            name: "Alex".into(),
            id: 42,
            to: Uuid::from_u128(2),
        };
        let text = serde_json::to_string(&event).expect("serializes");
        assert!(text.contains("\"t\":\"friend_req\""));
        let back: BusEvent = serde_json::from_str(&text).expect("parses");
        assert_eq!(back.actor(), (Uuid::from_u128(1), "Alex"));
    }

    #[test]
    fn processing_a_friend_request_adds_it_and_notifies() {
        let me = Uuid::from_u128(2);
        let sender = Uuid::from_u128(1);
        let mut store = OfflineStore::default();
        let out = process_event(
            &mut store,
            me,
            "Me",
            BusEvent::FriendReq {
                from: sender,
                name: "Alex".into(),
                id: 7,
                to: me,
            },
            100,
        );
        assert!(out.changed);
        assert!(store.incoming.contains_key(&7));
        assert!(matches!(
            out.chat.as_slice(),
            [ChatEvent::FriendRequestReceived { sender: s, .. }] if *s == sender
        ));
    }

    #[test]
    fn a_dm_message_creates_the_dm_for_the_recipient() {
        let sender = Uuid::from_u128(1);
        let me = Uuid::from_u128(2);
        let gid = dm_group_id(sender, me);
        let at = Utc::now();
        let mut store = OfflineStore::default();
        let out = process_event(
            &mut store,
            me,
            "Me",
            BusEvent::Msg {
                from: sender,
                name: "Alex".into(),
                group_id: gid,
                message_id: 55,
                sender,
                content: "hi".into(),
                sent_at: fixed(at),
            },
            at.timestamp(),
        );
        assert!(out.changed);
        let group = store.groups.get(&gid).expect("dm created");
        assert_eq!(group.members, vec![me, sender]);
        assert_eq!(group.messages.len(), 1);
        assert!(out.chat.iter().any(|event| matches!(
            event,
            ChatEvent::MessageReceived { message_id: 55, .. }
        )));
    }

    #[test]
    fn accepting_a_request_creates_a_friend() {
        let me = Uuid::from_u128(2);
        let sender = Uuid::from_u128(1);
        let mut store = OfflineStore::default();
        store.incoming.insert(
            7,
            RequestRec {
                id: 7,
                player: sender,
                created_at: Utc::now(),
            },
        );
        let accept = BusEvent::FriendAccept {
            from: me,
            name: "Me".into(),
            to: sender,
            req: 7,
        };

        // The requester receives the accept and gains a friend.
        let mut requester = OfflineStore::default();
        requester.outgoing.insert(
            7,
            RequestRec {
                id: 7,
                player: me,
                created_at: Utc::now(),
            },
        );
        let out = process_event(&mut requester, sender, "Alex", accept.clone(), 100);
        assert!(out.changed);
        assert!(requester.friends.contains_key(&me));
        assert!(requester.outgoing.is_empty());

        // The accepter already applied it locally, so its own echoed event is a no-op.
        let mut accepter = OfflineStore::default();
        accepter.friends.insert(
            sender,
            FriendRec {
                since: Utc::now(),
            },
        );
        let out = process_event(&mut accepter, me, "Me", accept, 100);
        assert!(!out.changed);
        assert!(accepter.friends.contains_key(&sender));
    }
}
