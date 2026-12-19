use reqwest::{Method, Url};
use serde::de::DeserializeOwned;
use uuid::Uuid;

use oneclient_auth::MinecraftAccount;
use oneclient_net::RequestError;

use crate::api::send_to;
use crate::models::{
    BlockedPlayer, CreateGroupRequest, CursorPage, EditMessageRequest, Friend, FriendRequest, GroupMessage,
    GroupSummary, IncomingSessionInvite, MAX_CURSOR_PAGE_SIZE, MAX_PAGE_SIZE, MAX_RESOLVE_BATCH, PlayerStatus, RenameGroupRequest, ResolveRequest, ResolveResponse,
    ResolvedPlayer, SendMessageRequest, SpecialChatStatus, StatusBody,
};
use crate::{PlusClient, PlusError, base_url, offline, session};

impl PlusClient {
    /// One page of conversations, most recently active first; pass the
    /// returned cursor back for the next page.
    pub async fn groups_page(
        &self,
        cursor: Option<&str>,
        limit: u64,
    ) -> Result<CursorPage<GroupSummary>, PlusError> {
        let account = self.account().await?;
        if account.is_offline() {
            return offline::groups_page(&account, cursor, limit).await;
        }
        self.page("/v1/groups", cursor, limit).await
    }

    pub async fn open_direct_message(&self, player: Uuid) -> Result<GroupSummary, PlusError> {
        let account = self.account().await?;
        if account.is_offline() {
            return offline::open_direct_message(&account, player).await;
        }
        self.json(Method::POST, self.url(&format!("/groups/dm/{player}"))?, None)
            .await
    }

    pub async fn create_group(
        &self,
        name: &str,
        members: &[Uuid],
    ) -> Result<GroupSummary, PlusError> {
        let account = self.account().await?;
        if account.is_offline() {
            return offline::create_group(&account, name, members).await;
        }
        let body = serialize(&CreateGroupRequest { name, members })?;
        self.json(Method::POST, self.url("/groups")?, Some(body))
            .await
    }

    pub async fn rename_group(&self, group_id: i32, name: &str) -> Result<(), PlusError> {
        let account = self.account().await?;
        if account.is_offline() {
            return offline::rename_group(&account, group_id, name).await;
        }
        let body = serialize(&RenameGroupRequest { name })?;
        self.unit(
            Method::PATCH,
            self.url(&format!("/v1/groups/{group_id}"))?,
            Some(body),
        )
        .await
    }

    pub async fn add_member(&self, group_id: i32, player: Uuid) -> Result<(), PlusError> {
        let account = self.account().await?;
        if account.is_offline() {
            return offline::add_member(&account, group_id, player).await;
        }
        self.unit(
            Method::POST,
            self.url(&format!("/groups/{group_id}/members/{player}"))?,
            None,
        )
        .await
    }

    pub async fn remove_member(&self, group_id: i32, player: Uuid) -> Result<(), PlusError> {
        let account = self.account().await?;
        if account.is_offline() {
            return offline::remove_member(&account, group_id, player).await;
        }
        self.unit(
            Method::DELETE,
            self.url(&format!("/groups/{group_id}/members/{player}"))?,
            None,
        )
        .await
    }

    pub async fn messages(
        &self,
        group_id: i32,
        before: Option<i64>,
        limit: Option<u64>,
    ) -> Result<Vec<GroupMessage>, PlusError> {
        let account = self.account().await?;
        if account.is_offline() {
            return offline::messages(&account, group_id, before, limit).await;
        }
        let mut url = self.url(&format!("/groups/{group_id}/messages"))?;
        {
            let mut query = url.query_pairs_mut();
            if let Some(before) = before {
                query.append_pair("before", &before.to_string());
            }
            if let Some(limit) = limit {
                query.append_pair("limit", &limit.min(MAX_PAGE_SIZE).to_string());
            }
        }

        self.json(Method::GET, url, None).await
    }

    pub async fn send_message(
        &self,
        group_id: i32,
        content: &str,
        idempotency_key: Uuid,
    ) -> Result<GroupMessage, PlusError> {
        let account = self.account().await?;
        if account.is_offline() {
            return offline::send_message(&account, group_id, content, idempotency_key).await;
        }
        let body = serialize(&SendMessageRequest {
            content,
            idempotency_key,
        })?;

        self.json(
            Method::POST,
            self.url(&format!("/groups/{group_id}/messages"))?,
            Some(body),
        )
        .await
    }

    pub async fn edit_message(
        &self,
        group_id: i32,
        message_id: i64,
        content: &str,
    ) -> Result<GroupMessage, PlusError> {
        let account = self.account().await?;
        if account.is_offline() {
            return offline::edit_message(&account, group_id, message_id, content).await;
        }
        let body = serialize(&EditMessageRequest { content })?;

        self.json(
            Method::PATCH,
            self.url(&format!("/groups/{group_id}/messages/{message_id}"))?,
            Some(body),
        )
        .await
    }

    pub async fn delete_message(&self, group_id: i32, message_id: i64) -> Result<(), PlusError> {
        let account = self.account().await?;
        if account.is_offline() {
            return offline::delete_message(&account, group_id, message_id).await;
        }
        self.unit(
            Method::DELETE,
            self.url(&format!("/groups/{group_id}/messages/{message_id}"))?,
            None,
        )
        .await
    }

    pub async fn mark_read(&self, group_id: i32, message_id: i64) -> Result<(), PlusError> {
        let account = self.account().await?;
        if account.is_offline() {
            return offline::mark_read(&account, group_id, message_id).await;
        }
        self.unit(
            Method::POST,
            self.url(&format!("/groups/{group_id}/read/{message_id}"))?,
            None,
        )
        .await
    }

    pub async fn friends(&self) -> Result<Vec<Friend>, PlusError> {
        let account = self.account().await?;
        if account.is_offline() {
            return offline::friends(&account).await;
        }
        self.paged("/v1/social/friends").await
    }

    pub async fn remove_friend(&self, player: Uuid) -> Result<(), PlusError> {
        let account = self.account().await?;
        if account.is_offline() {
            return offline::remove_friend(&account, player).await;
        }
        self.unit(
            Method::DELETE,
            self.url(&format!("/social/friends/{player}"))?,
            None,
        )
        .await
    }

    pub async fn incoming_requests(&self) -> Result<Vec<FriendRequest>, PlusError> {
        let account = self.account().await?;
        if account.is_offline() {
            return offline::incoming_requests(&account).await;
        }
        self.paged("/v1/social/requests/incoming").await
    }

    pub async fn outgoing_requests(&self) -> Result<Vec<FriendRequest>, PlusError> {
        let account = self.account().await?;
        if account.is_offline() {
            return offline::outgoing_requests(&account).await;
        }
        self.paged("/v1/social/requests/outgoing").await
    }

    pub async fn send_friend_request(
        &self,
        player: Uuid,
    ) -> Result<Option<FriendRequest>, PlusError> {
        let account = self.account().await?;
        if account.is_offline() {
            return offline::send_friend_request(&account, player).await;
        }
        self.json(
            Method::POST,
            self.url(&format!("/social/requests/{player}"))?,
            None,
        )
        .await
    }

    pub async fn accept_request(&self, request_id: i32) -> Result<(), PlusError> {
        let account = self.account().await?;
        if account.is_offline() {
            return offline::accept_request(&account, request_id).await;
        }
        self.unit(
            Method::POST,
            self.url(&format!("/social/requests/{request_id}/accept"))?,
            None,
        )
        .await
    }

    pub async fn decline_request(&self, request_id: i32) -> Result<(), PlusError> {
        let account = self.account().await?;
        if account.is_offline() {
            return offline::decline_request(&account, request_id).await;
        }
        self.unit(
            Method::POST,
            self.url(&format!("/social/requests/{request_id}/decline"))?,
            None,
        )
        .await
    }

    pub async fn incoming_session_invites(&self) -> Result<Vec<IncomingSessionInvite>, PlusError> {
        let account = self.account().await?;
        if account.is_offline() {
            return Ok(Vec::new());
        }
        self.json(Method::GET, self.url("/sessions/invites/incoming")?, None)
            .await
    }

    pub async fn decline_session_invite(&self, invite_id: i32) -> Result<(), PlusError> {
        let account = self.account().await?;
        if account.is_offline() {
            return Ok(());
        }
        self.unit(
            Method::POST,
            self.url(&format!("/sessions/invites/{invite_id}/decline"))?,
            None,
        )
        .await
    }

    pub async fn cancel_request(&self, request_id: i32) -> Result<(), PlusError> {
        let account = self.account().await?;
        if account.is_offline() {
            return offline::cancel_request(&account, request_id).await;
        }
        self.unit(
            Method::DELETE,
            self.url(&format!("/social/requests/{request_id}"))?,
            None,
        )
        .await
    }

    pub async fn blocked(&self) -> Result<Vec<BlockedPlayer>, PlusError> {
        let account = self.account().await?;
        if account.is_offline() {
            return offline::blocked(&account).await;
        }
        self.paged("/v1/social/blocked").await
    }

    pub async fn block(&self, player: Uuid) -> Result<(), PlusError> {
        let account = self.account().await?;
        if account.is_offline() {
            return offline::block(&account, player).await;
        }
        self.unit(
            Method::POST,
            self.url(&format!("/social/blocked/{player}"))?,
            None,
        )
        .await
    }

    pub async fn unblock(&self, player: Uuid) -> Result<(), PlusError> {
        let account = self.account().await?;
        if account.is_offline() {
            return offline::unblock(&account, player).await;
        }
        self.unit(
            Method::DELETE,
            self.url(&format!("/social/blocked/{player}"))?,
            None,
        )
        .await
    }

    pub async fn special_chat(&self) -> Result<SpecialChatStatus, PlusError> {
        let account = self.account().await?;
        if account.is_offline() {
            return offline::special_chat(&account).await;
        }
        self.json(Method::GET, self.url("/special-chat")?, None)
            .await
    }

    pub async fn status(&self) -> Result<PlayerStatus, PlusError> {
        let account = self.account().await?;
        if account.is_offline() {
            return offline::status(&account).await;
        }
        let body: StatusBody = self
            .json(Method::GET, self.url("/account/status")?, None)
            .await?;
        Ok(body.status)
    }

    pub async fn set_status(&self, status: PlayerStatus) -> Result<(), PlusError> {
        let account = self.account().await?;
        if account.is_offline() {
            return offline::set_status(&account, status).await;
        }
        let body = serialize(&StatusBody { status })?;
        self.unit(Method::PUT, self.url("/account/status")?, Some(body))
            .await
    }

    pub async fn resolve_players(&self, ids: &[Uuid]) -> Result<Vec<ResolvedPlayer>, PlusError> {
        let account = self.account().await?;
        if account.is_offline() {
            return offline::resolve_players(&account, ids).await;
        }
        let mut resolved = Vec::with_capacity(ids.len());

        for chunk in ids.chunks(MAX_RESOLVE_BATCH) {
            let body = serialize(&ResolveRequest { ids: chunk })?;
            let page: ResolveResponse = self
                .json(Method::POST, self.url("/players/resolve")?, Some(body))
                .await?;
            resolved.extend(page.players);
        }

        Ok(resolved)
    }

    pub async fn lookup_username(&self, username: &str) -> Result<Option<Uuid>, PlusError> {
        let account = self.account().await?;
        if account.is_offline() {
            return offline::lookup_username(&account, username).await;
        }
        let mut url = self.url("/players/by-username")?;
        url.path_segments_mut()
            .map_err(|()| url::ParseError::RelativeUrlWithCannotBeABaseBase)?
            .push(username);

        match self.json::<ResolvedPlayer>(Method::GET, url, None).await {
            Ok(player) => Ok(Some(player.id)),
            Err(err) if err.is_not_found() => Ok(None),
            Err(err) => Err(err),
        }
    }

    fn url(&self, path: &str) -> Result<Url, PlusError> {
        Ok(Url::parse(&format!("{}{path}", base_url()))?)
    }

    async fn paged<T: DeserializeOwned>(&self, path: &str) -> Result<Vec<T>, PlusError> {
        let mut items = Vec::new();
        let mut cursor: Option<String> = None;

        loop {
            let page: CursorPage<T> = self
                .page(path, cursor.as_deref(), MAX_CURSOR_PAGE_SIZE)
                .await?;
            items.extend(page.items);

            match page.cursor {
                Some(next) => cursor = Some(next),
                None => return Ok(items),
            }
        }
    }

    async fn page<T: DeserializeOwned>(
        &self,
        path: &str,
        cursor: Option<&str>,
        limit: u64,
    ) -> Result<CursorPage<T>, PlusError> {
        let mut url = self.url(path)?;
        {
            let mut query = url.query_pairs_mut();
            query.append_pair("limit", &limit.min(MAX_CURSOR_PAGE_SIZE).to_string());
            if let Some(cursor) = cursor {
                query.append_pair("cursor", cursor);
            }
        }
        self.json(Method::GET, url, None).await
    }

    async fn account(&self) -> Result<MinecraftAccount, PlusError> {
        session::current_account(&self.auth)
            .await?
            .ok_or(PlusError::NoAccount)
    }

    async fn json<T: DeserializeOwned>(
        &self,
        method: Method,
        url: Url,
        body: Option<serde_json::Value>,
    ) -> Result<T, PlusError> {
        let account = self.account().await?;
        Ok(send_to(&account, method, url.as_str(), body.as_ref())
            .await?
            .json::<T>()
            .await?)
    }

    async fn unit(
        &self,
        method: Method,
        url: Url,
        body: Option<serde_json::Value>,
    ) -> Result<(), PlusError> {
        let account = self.account().await?;
        send_to(&account, method, url.as_str(), body.as_ref()).await?;
        Ok(())
    }
}

fn serialize<T: serde::Serialize>(value: &T) -> Result<serde_json::Value, PlusError> {
    serde_json::to_value(value)
        .map_err(|err| PlusError::Request(RequestError::SerializeError(err)))
}
