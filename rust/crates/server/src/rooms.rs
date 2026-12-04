//! GameCenter 房间协议：与原站点 `scripts/server.mjs` 的 WebSocket 实现逐事件对齐。
//!
//! 原版用 Node 的 `ws` + 一个 `Map<roomId, Room>`，成员是 socket 集合。这里把「成员」
//! 抽象成 `mpsc::UnboundedSender`，房间状态放在 `Mutex<Rooms>` 里。所有对外可见的
//! 消息形状（`_evt`、`gcID`、`players`、`host` 等）保持原样。

use std::collections::HashMap;

use serde_json::{json, Map, Value};

/// 房间成员上限（原版 `max: 2` 硬编码在 `findAny` 里）。
const DEFAULT_MAX: usize = 2;

/// 一个成员的句柄。发送端由连接任务持有，`id` 是原版语义里的 `playerId`。
#[derive(Clone)]
pub struct Member {
    pub id: String,
    pub sink: tokio::sync::mpsc::UnboundedSender<String>,
    /// 客户端 `user` 数据，原版挂在 socket 属性上。
    pub user: Value,
}

/// 房间。成员用 `Vec` 保序（原版用 `Set`，插入顺序一致）。
pub struct Room {
    pub id: String,
    pub kind: String,
    pub members: Vec<Member>,
    pub max: usize,
    pub host: String,
}

impl Room {
    fn players(&self) -> Value {
        Value::Array(
            self.members
                .iter()
                .map(|member| json!({ "id": member.id, "data": member.user }))
                .collect(),
        )
    }
}

/// 全部房间状态。每个连接一个任务，共享这一把锁；临界区都是内存操作，很快。
#[derive(Default)]
pub struct Rooms {
    rooms: HashMap<String, Room>,
    /// 连接 id → 所在房间 id，免去遍历所有房间做 `leave`。
    membership: HashMap<String, String>,
}

impl Rooms {
    pub fn new() -> Self {
        Self::default()
    }

    /// 房间数（测试与将来的健康检查用）。
    #[allow(dead_code)]
    pub fn room_count(&self) -> usize {
        self.rooms.len()
    }

    /// 处理一条客户端消息，返回需要回给该连接的消息（直接发送的响应）。
    ///
    /// 广播类消息由本函数直接写进其他成员的 `sink`，不进入返回值。
    pub fn handle(&mut self, connection: &Member, text: &str) -> Vec<String> {
        if text == "ping" {
            return vec!["pong".to_string()];
        }
        let Ok(message) = serde_json::from_str::<Value>(text) else {
            return vec![protocol_error("Unexpected token in JSON")];
        };
        let Some(object) = message.as_object() else {
            return vec![protocol_error("Message is not an object")];
        };
        let event = object.get("_evt").and_then(Value::as_str).unwrap_or("");
        match event {
            "findAny" => self.find_any(connection, object),
            "join" | "watch" => self.join(connection, object, event),
            "leave" => {
                self.leave(connection);
                vec![envelope("leave_response", json!({ "success": true }))]
            }
            "update_user_data" => {
                self.update_user_data(connection, object);
                Vec::new()
            }
            "request_state" => match self.room_of(&connection.id) {
                Some(room) => vec![envelope(
                    "rebroadcast_players",
                    json!({ "data": room.players() }),
                )],
                None => Vec::new(),
            },
            "roomCount" => {
                let room_id = object.get("roomId").and_then(Value::as_str).unwrap_or("");
                let count = self.rooms.get(room_id).map_or(0, |room| room.members.len());
                vec![envelope("roomCount_response", json!({ "count": count }))]
            }
            "pin" | "unpin" | "broadcast" | "server_data" | "start_game" | "end_game" => {
                self.broadcast(connection, event, &message);
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    /// `binary:` 前缀的裸广播：把原样数据（补上 `from`）发给同房间其他成员。
    pub fn broadcast_binary(&self, connection: &Member, payload: &str) {
        let Some(room) = self.room_of(&connection.id) else {
            return;
        };
        let outgoing = match serde_json::from_str::<Value>(payload) {
            Ok(Value::Array(items)) => Value::Array(items),
            Ok(Value::Object(mut object)) => {
                object.insert("from".into(), Value::String(connection.id.clone()));
                Value::Array(vec![Value::Object(object)])
            }
            _ => return,
        };
        let text = outgoing.to_string();
        for member in &room.members {
            let _ = member.sink.send(text.clone());
        }
    }

    /// `findAny`：找同类型未满房间，否则新建。
    fn find_any(&mut self, _connection: &Member, object: &Map<String, Value>) -> Vec<String> {
        let kind = object
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let force_new = object
            .get("forceNewRoom")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let existing = if force_new {
            None
        } else {
            self.rooms
                .values()
                .find(|room| room.kind == kind && room.members.len() < room.max)
                .map(|room| room.id.clone())
        };

        let room_id = match existing {
            Some(id) => id,
            None => {
                let id = format!("{}/{}", kind, random_uuid());
                self.rooms.insert(
                    id.clone(),
                    Room {
                        id: id.clone(),
                        kind,
                        members: Vec::new(),
                        max: DEFAULT_MAX,
                        host: String::new(),
                    },
                );
                id
            }
        };
        vec![envelope("findAny_response", json!({ "id": room_id }))]
    }

    /// `join` / `watch`：先离开旧房间，再尝试进入目标房间。
    fn join(
        &mut self,
        connection: &Member,
        object: &Map<String, Value>,
        event: &str,
    ) -> Vec<String> {
        self.leave(connection);
        let room_id = object
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if room_id.is_empty() {
            return vec![envelope(
                &format!("{event}_response"),
                json!({ "success": false }),
            )];
        }
        let requested_max = object
            .get("MAX_IN_ROOM")
            .and_then(Value::as_u64)
            .map(|value| value as usize)
            .unwrap_or(DEFAULT_MAX);

        if !self.rooms.contains_key(&room_id) {
            let kind = room_id.split('/').next().unwrap_or("").to_string();
            self.rooms.insert(
                room_id.clone(),
                Room {
                    id: room_id.clone(),
                    kind,
                    members: Vec::new(),
                    max: requested_max,
                    host: String::new(),
                },
            );
        }

        // 取出房间做检查，随后写回；临界区在同一次锁内，不会丢更新。
        let user = object.get("user").cloned().unwrap_or_else(|| json!({}));
        let mut joins_others: Vec<String> = Vec::new();
        let response;
        {
            let room = self.rooms.get_mut(&room_id).expect("上面刚确认存在");
            if room.members.len() >= room.max {
                return vec![envelope(
                    &format!("{event}_response"),
                    json!({ "success": false }),
                )];
            }
            let previous: Vec<String> = room
                .members
                .iter()
                .map(|member| member.id.clone())
                .collect();
            let mut joined = connection.clone();
            joined.user = user.clone();
            room.members.push(joined);
            if room.host.is_empty() {
                room.host = connection.id.clone();
            }
            let is_host = room.host == connection.id;
            response = envelope(
                &format!("{event}_response"),
                json!({
                    "success": true,
                    "myID": connection.id,
                    "host": is_host,
                    "players": room.players(),
                }),
            );
            for previous_id in previous {
                joins_others.push(previous_id);
            }
            self.membership
                .insert(connection.id.clone(), room_id.clone());
        }

        // 给房间里原有的成员发 open_connection（原版只发给「之前就在」的人）。
        if let Some(room) = self.rooms.get(&room_id) {
            for member in &room.members {
                if joins_others.contains(&member.id) {
                    let _ = member.sink.send(envelope(
                        "open_connection",
                        json!({ "gcID": connection.id, "data": user }),
                    ));
                }
            }
        }
        vec![response]
    }

    /// 离开当前房间，把 `player_disconnect` / `become_host` 发给剩下的人。
    pub fn leave(&mut self, connection: &Member) {
        let Some(room_id) = self.membership.remove(&connection.id) else {
            return;
        };
        let Some(room) = self.rooms.get_mut(&room_id) else {
            return;
        };
        let previous_host = room.host.clone();
        room.members.retain(|member| member.id != connection.id);

        let disconnect = envelope("player_disconnect", json!({ "gcID": connection.id }));
        for member in &room.members {
            let _ = member.sink.send(disconnect.clone());
        }

        // 房主离开时把房主位让给剩下第一个成员。
        if previous_host == connection.id && !room.members.is_empty() {
            let next = room.members[0].id.clone();
            room.host = next.clone();
            if let Some(member) = room.members.iter().find(|member| member.id == next) {
                let _ = member.sink.send(envelope("become_host", json!({})));
            }
        }

        if room.members.is_empty() {
            self.rooms.remove(&room_id);
        }
    }

    /// `update_user_data`：更新自己的 `user` 并转发给其他成员。
    fn update_user_data(&mut self, connection: &Member, object: &Map<String, Value>) {
        let data = object.get("data").cloned().unwrap_or_else(|| json!({}));
        let Some(room_id) = self.membership.get(&connection.id).cloned() else {
            return;
        };
        let Some(room) = self.rooms.get_mut(&room_id) else {
            return;
        };
        if let Some(member) = room
            .members
            .iter_mut()
            .find(|member| member.id == connection.id)
        {
            member.user = data.clone();
        }
        let message = envelope(
            "update_user_data",
            json!({ "data": { "gcID": connection.id, "data": data } }),
        );
        for member in &room.members {
            if member.id != connection.id {
                let _ = member.sink.send(message.clone());
            }
        }
    }

    /// 原样群发（含发给自己的那条事件的语义：原版遍历整个房间，包括发送者）。
    fn broadcast(&self, connection: &Member, event: &str, message: &Value) {
        let Some(room) = self.room_of(&connection.id) else {
            return;
        };
        let payload = envelope(
            event,
            Value::Object(message.as_object().cloned().unwrap_or_default()),
        );
        for member in &room.members {
            let _ = member.sink.send(payload.clone());
        }
    }

    fn room_of(&self, connection_id: &str) -> Option<&Room> {
        self.membership
            .get(connection_id)
            .and_then(|room_id| self.rooms.get(room_id))
    }

    /// 生成一个连接 id（原版是 `crypto.randomUUID()`）。
    pub fn new_session_id() -> String {
        random_uuid()
    }
}

/// 构造 `{...data, _evt: event}` 形状的消息。原版是 `JSON.stringify({...data, _evt})`，
/// 所以 `_evt` 会覆盖 data 里同名键，且顺序排在最后。
fn envelope(event: &str, data: Value) -> String {
    let mut object = match data {
        Value::Object(map) => map,
        other => {
            let mut map = Map::new();
            map.insert("data".into(), other);
            map
        }
    };
    object.insert("_evt".into(), Value::String(event.to_string()));
    Value::Object(object).to_string()
}

fn protocol_error(message: &str) -> String {
    envelope("protocol_error", json!({ "message": message }))
}

/// 128 位随机 UUID v4 文本。用 `rand` 的线程本地 RNG，避免自写熵源。
pub fn random_uuid() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    // 版本 4 + 变体 RFC 4122。
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn channel_member(id: &str) -> (Member, tokio::sync::mpsc::UnboundedReceiver<String>) {
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        (
            Member {
                id: id.to_string(),
                sink: sender,
                user: json!({}),
            },
            receiver,
        )
    }

    #[test]
    fn uuid_is_v4_shaped() {
        let id = random_uuid();
        assert_eq!(id.len(), 36);
        let parts: Vec<&str> = id.split('-').collect();
        assert_eq!(parts.len(), 5);
        assert_eq!(&parts[0].len(), &8);
        assert!(parts[2].starts_with('4'), "版本位应为 4：{id}");
        assert!(
            matches!(parts[3].as_bytes()[0], b'8' | b'9' | b'a' | b'b'),
            "{id}"
        );
        assert_ne!(id, random_uuid());
    }

    #[tokio::test]
    async fn ping_pong_and_find_any_shares_room() {
        let mut rooms = Rooms::new();
        let (first, _first_rx) = channel_member("a");
        let (second, _second_rx) = channel_member("b");

        let reply = rooms.handle(&first, r#"{"_evt":"findAny","type":"game"}"#);
        assert_eq!(reply.len(), 1);
        let parsed: Value = serde_json::from_str(&reply[0]).expect("JSON");
        assert_eq!(parsed["_evt"], "findAny_response");
        let room_id = parsed["id"].as_str().expect("id").to_string();

        let reply = rooms.handle(&second, r#"{"_evt":"findAny","type":"game"}"#);
        let parsed: Value = serde_json::from_str(&reply[0]).expect("JSON");
        assert_eq!(parsed["id"], room_id, "同类型应复用未满房间");

        assert_eq!(rooms.handle(&first, "ping"), vec!["pong".to_string()]);
    }

    #[tokio::test]
    async fn join_announces_open_connection_to_existing_members() {
        let mut rooms = Rooms::new();
        let (first, mut first_rx) = channel_member("a");
        let (second, _second_rx) = channel_member("b");

        let first_reply = rooms.handle(
            &first,
            r#"{"_evt":"join","id":"room/1","user":{"name":"A"}}"#,
        );
        let parsed: Value = serde_json::from_str(&first_reply[0]).expect("JSON");
        assert_eq!(parsed["_evt"], "join_response");
        assert_eq!(parsed["success"], true);
        assert_eq!(parsed["host"], true, "第一个进房的人是房主");
        assert_eq!(parsed["myID"], "a");

        rooms.handle(
            &second,
            r#"{"_evt":"join","id":"room/1","user":{"name":"B"}}"#,
        );

        // 第一个成员应收到 open_connection。
        let notice = first_rx.try_recv().expect("应收到 open_connection");
        let parsed: Value = serde_json::from_str(&notice).expect("JSON");
        assert_eq!(parsed["_evt"], "open_connection");
        assert_eq!(parsed["gcID"], "b");
        assert_eq!(parsed["data"]["name"], "B");
    }

    #[tokio::test]
    async fn room_capacity_is_enforced() {
        let mut rooms = Rooms::new();
        let members: Vec<_> = (0..3)
            .map(|index| channel_member(&format!("m{index}")))
            .collect();
        rooms.handle(&members[0].0, r#"{"_evt":"join","id":"room/2"}"#);
        rooms.handle(&members[1].0, r#"{"_evt":"join","id":"room/2"}"#);
        let reply = rooms.handle(&members[2].0, r#"{"_evt":"join","id":"room/2"}"#);
        let parsed: Value = serde_json::from_str(&reply[0]).expect("JSON");
        assert_eq!(parsed["success"], false, "第三个成员应被拒绝");
    }

    #[tokio::test]
    async fn host_transfers_and_empty_rooms_are_removed() {
        let mut rooms = Rooms::new();
        let (first, mut first_rx) = channel_member("a");
        let (second, mut second_rx) = channel_member("b");
        rooms.handle(&first, r#"{"_evt":"join","id":"room/3"}"#);
        rooms.handle(&second, r#"{"_evt":"join","id":"room/3"}"#);
        // 清掉可能的 open_connection。
        let _ = first_rx.try_recv();

        rooms.leave(&first);
        let notice = second_rx.try_recv().expect("应收到 player_disconnect");
        let parsed: Value = serde_json::from_str(&notice).expect("JSON");
        assert_eq!(parsed["_evt"], "player_disconnect");
        let notice = second_rx.try_recv().expect("应收到 become_host");
        let parsed: Value = serde_json::from_str(&notice).expect("JSON");
        assert_eq!(parsed["_evt"], "become_host");

        assert_eq!(rooms.room_count(), 1);
        rooms.leave(&second);
        assert_eq!(rooms.room_count(), 0, "空房间应被删除");
    }

    #[tokio::test]
    async fn update_user_data_is_forwarded_to_others_only() {
        let mut rooms = Rooms::new();
        let (first, mut first_rx) = channel_member("a");
        let (second, mut second_rx) = channel_member("b");
        rooms.handle(&first, r#"{"_evt":"join","id":"room/4"}"#);
        rooms.handle(&second, r#"{"_evt":"join","id":"room/4"}"#);
        let _ = first_rx.try_recv();
        let _ = second_rx.try_recv();

        rooms.handle(&first, r#"{"_evt":"update_user_data","data":{"score":7}}"#);
        let notice = second_rx.try_recv().expect("b 应收到转发");
        let parsed: Value = serde_json::from_str(&notice).expect("JSON");
        assert_eq!(parsed["_evt"], "update_user_data");
        assert_eq!(parsed["data"]["gcID"], "a");
        assert_eq!(parsed["data"]["data"]["score"], 7);
        assert!(first_rx.try_recv().is_err(), "发送者不应收到自己的更新");
    }

    #[tokio::test]
    async fn invalid_json_yields_protocol_error() {
        let mut rooms = Rooms::new();
        let (member, _rx) = channel_member("a");
        let reply = rooms.handle(&member, "{not json");
        let parsed: Value = serde_json::from_str(&reply[0]).expect("JSON");
        assert_eq!(parsed["_evt"], "protocol_error");
    }

    #[test]
    fn envelope_overrides_existing_event_key() {
        // JSON 对象键序对解析方没有语义，这里只断言 `_evt` 被正确覆盖、其余字段保留。
        let text = envelope("x", json!({"_evt": "old", "a": 1}));
        let parsed: Value = serde_json::from_str(&text).expect("JSON");
        assert_eq!(parsed["_evt"], "x");
        assert_eq!(parsed["a"], 1);
        // 非对象负载会被包进 `data` 字段，与原版 `{...data, _evt}` 在原始值上的行为对齐。
        let text = envelope("y", json!(42));
        let parsed: Value = serde_json::from_str(&text).expect("JSON");
        assert_eq!(parsed["data"], 42);
        assert_eq!(parsed["_evt"], "y");
    }
}
