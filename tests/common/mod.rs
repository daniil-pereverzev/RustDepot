//! Shared helpers for integration tests: temporary databases, seed data.
#![allow(dead_code)]

use std::sync::Arc;

use rustdepot::bot::app_state::AppState;
use rustdepot::config::Config;
use rustdepot::database;
use rustdepot::domain::Role;
use rustdepot::localization::Locales;
use sqlx::SqlitePool;
use telers::client::Reqwest;
use telers::client::telegram::{APIServer, BareFilesPathWrapper};
use telers::types::Update;
use telers::{Bot, Dispatcher};
use tempfile::TempDir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

pub struct TestDb {
    pub pool: SqlitePool,
    pub config: Config,
    _dir: TempDir,
}

impl TestDb {
    pub async fn conn(&self) -> sqlx::pool::PoolConnection<sqlx::Sqlite> {
        self.pool.acquire().await.expect("acquire connection")
    }
}

/// Create a fresh temporary database with migrations and seed applied.
pub async fn setup() -> TestDb {
    setup_with_locale("en").await
}

pub async fn setup_with_locale(locale: &str) -> TestDb {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("test.db");
    let pool = database::connect_path(&path).await.expect("pool");
    database::migrate(&pool).await.expect("migrations");
    let config = Config {
        bot_token: "123456:test-token".to_string(),
        owner_id: 4242,
        data_dir: dir.path().to_path_buf(),
        default_locale: locale.to_string(),
        telegram_api_id: None,
        telegram_api_hash: None,
        mistral_api_key: None,
    };
    database::seed(&pool, &config).await.expect("seed");
    TestDb {
        pool,
        config,
        _dir: dir,
    }
}

/// Insert a plain user directly (bypassing telegram).
pub async fn insert_user(pool: &SqlitePool, id: i64, role: Role) {
    let mut conn = pool.acquire().await.unwrap();
    rustdepot::database::repositories::users::UserRepo::upsert_telegram_user(
        &mut conn,
        id,
        Some("testuser"),
        Some("Test"),
    )
    .await
    .unwrap();
    rustdepot::database::repositories::users::UserRepo::set_role(&mut conn, id, role)
        .await
        .unwrap();
}

// ----- mock telegram harness -----

pub const TEST_TOKEN: &str = "123456:test-token";
pub const OWNER_ID: i64 = 4242;
pub const USER_ID: i64 = 1001;

pub struct TestBot {
    pub app: AppState,
    pub bot: Bot,
    pub mock: MockServer,
    pub db: TestDb,
}

/// Application state + bot pointed at a local mock telegram API server.
pub async fn setup_bot() -> TestBot {
    let db = setup().await;
    let mock = MockServer::start().await;
    let api = APIServer::new(
        &format!("{}/bot{{token}}/{{method_name}}", mock.uri()),
        &format!("{}/file/bot{{token}}/{{path}}", mock.uri()),
        false,
        BareFilesPathWrapper,
    );
    let client = Reqwest::default().with_api_server(std::borrow::Cow::Owned(api));
    let bot = Bot::with_client(TEST_TOKEN, client);
    let locales = Locales::load_embedded().expect("locales");
    let app = AppState::new(db.pool.clone(), db.config.clone(), locales);
    app.initialize_localization()
        .await
        .expect("localization init");
    // Existing integration tests explicitly exercise the classic representation.
    // Rich tests opt in through `enable_rich`/`enable_branding`, so an unexpected
    // mock 404 can never make a classic assertion pass via fallback.
    rustdepot::services::settings::set(
        &db.pool,
        rustdepot::domain::settings::keys::RICH_MENU_ENABLED,
        "0",
    )
    .await
    .expect("classic rich setting");
    rustdepot::services::settings::set(
        &db.pool,
        rustdepot::domain::settings::keys::BRANDING_ENABLED,
        "0",
    )
    .await
    .expect("classic branding setting");
    app.set_rich_messages_runtime(false);
    TestBot { app, bot, mock, db }
}

impl TestBot {
    pub fn dispatcher(&self) -> Dispatcher {
        Dispatcher::builder()
            .main_router(rustdepot::bot::build_router().configure_default())
            .bot(self.bot.clone())
            .extension(self.app.clone())
            .build()
    }

    pub async fn enable_rich(&self) {
        rustdepot::services::settings::set(
            &self.db.pool,
            rustdepot::domain::settings::keys::RICH_MENU_ENABLED,
            "1",
        )
        .await
        .expect("enable rich setting");
        self.app.set_rich_messages_runtime(true);
    }

    pub async fn enable_branding(&self) {
        rustdepot::services::settings::set(
            &self.db.pool,
            rustdepot::domain::settings::keys::BRANDING_ENABLED,
            "1",
        )
        .await
        .expect("enable branding setting");
    }

    /// Feed a raw telegram update JSON through the real router.
    pub async fn feed(&self, dispatcher: &mut Dispatcher, update_json: &str) {
        let update: Update = serde_json::from_str(update_json).expect("valid update json");
        dispatcher
            .feed_update(self.bot.clone(), Arc::new(update))
            .await
            .expect("update processed");
    }

    /// Mount a mock response for a telegram method (JSON result).
    pub async fn mock_method(&self, method_name: &str, result: serde_json::Value) {
        Mock::given(method("POST"))
            .and(path(format!("/bot{TEST_TOKEN}/{method_name}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "ok": true,
                "result": result,
            })))
            .mount(&self.mock)
            .await;
    }

    pub async fn mock_telegram_error(&self, method_name: &str, description: &str) {
        Mock::given(method("POST"))
            .and(path(format!("/bot{TEST_TOKEN}/{method_name}")))
            .respond_with(ResponseTemplate::new(400).set_body_json(serde_json::json!({
                "ok": false,
                "error_code": 400,
                "description": description,
            })))
            .mount(&self.mock)
            .await;
    }

    pub async fn mock_telegram_error_once(&self, method_name: &str, description: &str) {
        Mock::given(method("POST"))
            .and(path(format!("/bot{TEST_TOKEN}/{method_name}")))
            .respond_with(ResponseTemplate::new(400).set_body_json(serde_json::json!({
                "ok": false,
                "error_code": 400,
                "description": description,
            })))
            .up_to_n_times(1)
            .mount(&self.mock)
            .await;
    }

    pub async fn mock_telegram_retry_after_once(&self, method_name: &str, seconds: i64) {
        Mock::given(method("POST"))
            .and(path(format!("/bot{TEST_TOKEN}/{method_name}")))
            .respond_with(ResponseTemplate::new(429).set_body_json(serde_json::json!({
                "ok": false,
                "error_code": 429,
                "description": "Too Many Requests",
                "parameters": {"retry_after": seconds},
            })))
            .up_to_n_times(1)
            .mount(&self.mock)
            .await;
    }

    /// Mount the standard answerCallbackQuery + edit/send responses.
    pub async fn mock_common(&self) {
        self.mock_method("answerCallbackQuery", serde_json::json!(true))
            .await;
        self.mock_method("sendMessage", message_result()).await;
        self.mock_method("sendRichMessage", rich_message_result())
            .await;
        self.mock_method("editMessageText", message_result()).await;
        self.mock_method("editMessageCaption", message_result())
            .await;
        self.mock_method("sendPhoto", photo_message_result()).await;
        self.mock_method("sendDocument", document_message_result())
            .await;
        self.mock_method("editMessageMedia", photo_message_result())
            .await;
    }

    /// All requests received by the mock so far.
    pub async fn requests(&self) -> Vec<wiremock::Request> {
        self.mock.received_requests().await.expect("requests")
    }

    /// Raw bodies of requests to a given method. Telers sends
    /// multipart/form-data, so bodies are inspected as text.
    pub async fn bodies_for(&self, method_name: &str) -> Vec<String> {
        let suffix = format!("/{method_name}");
        self.requests()
            .await
            .into_iter()
            .filter(|r| r.url.path().ends_with(&suffix))
            .map(|r| String::from_utf8_lossy(&r.body).into_owned())
            .collect()
    }
}

/// Minimal message JSON that deserializes into telers' Message enum.
pub fn message_result() -> serde_json::Value {
    serde_json::json!({
        "message_id": 1,
        "date": 1_700_000_000,
        "chat": {"id": USER_ID, "type": "private"},
        "text": "ok"
    })
}

pub fn photo_message_result() -> serde_json::Value {
    serde_json::json!({
        "message_id": 1,
        "date": 1_700_000_000,
        "chat": {"id": USER_ID, "type": "private"},
        "photo": [{"file_id": "p1", "file_unique_id": "pu1", "width": 10, "height": 10}]
    })
}

pub fn rich_message_result() -> serde_json::Value {
    serde_json::json!({
        "message_id": 1,
        "date": 1_700_000_000,
        "chat": {"id": USER_ID, "type": "private"},
        "rich_message": {
            "blocks": [{"type": "paragraph", "text": "ok"}]
        }
    })
}

pub fn rich_photo_message_result(file_id: &str) -> serde_json::Value {
    serde_json::json!({
        "message_id": 1,
        "date": 1_700_000_000,
        "chat": {"id": USER_ID, "type": "private"},
        "rich_message": {
            "blocks": [{
                "type": "photo",
                "photo": [{
                    "file_id": file_id,
                    "file_unique_id": "rich-pu1",
                    "width": 800,
                    "height": 600
                }]
            }]
        }
    })
}

pub fn document_message_result() -> serde_json::Value {
    serde_json::json!({
        "message_id": 1,
        "date": 1_700_000_000,
        "chat": {"id": USER_ID, "type": "private"},
        "document": {"file_id": "d1", "file_unique_id": "du1"}
    })
}

/// Update JSON: private text message from a user.
pub fn text_update(user_id: i64, text: &str) -> String {
    let entities = if text.starts_with('/') {
        format!(
            r#","entities":[{{"type":"bot_command","offset":0,"length":{}}}]"#,
            text.len()
        )
    } else {
        String::new()
    };
    format!(
        r#"{{"update_id":1,"message":{{"message_id":10,"date":1700000000,"chat":{{"id":{user_id},"type":"private"}},"from":{{"id":{user_id},"is_bot":false,"first_name":"Test"}},"text":"{text}"{entities}}}}}"#
    )
}

/// Update JSON: callback query from a user on a bot text message.
pub fn callback_update(user_id: i64, data: &str) -> String {
    format!(
        r#"{{"update_id":2,"callback_query":{{"id":"cb-{data}","from":{{"id":{user_id},"is_bot":false,"first_name":"Test"}},"message":{{"message_id":10,"date":1700000000,"chat":{{"id":{user_id},"type":"private"}},"text":"menu"}},"chat_instance":"ci","data":"{data}"}}}}"#
    )
}

/// Update JSON: private photo message from a user (largest size last, as
/// telegram sends them).
pub fn photo_update(user_id: i64, file_id: &str) -> String {
    format!(
        r#"{{"update_id":3,"message":{{"message_id":11,"date":1700000000,"chat":{{"id":{user_id},"type":"private"}},"from":{{"id":{user_id},"is_bot":false,"first_name":"Test"}},"photo":[{{"file_id":"small","file_unique_id":"su1","width":90,"height":90}},{{"file_id":"{file_id}","file_unique_id":"u-{file_id}","width":800,"height":800}}]}}}}"#
    )
}

/// Update JSON: text message carrying a custom emoji entity (what a client
/// sends when the user picks a custom emoji from a pack).
pub fn custom_emoji_text_update(user_id: i64, emoji_id: &str) -> String {
    format!(
        r#"{{"update_id":4,"message":{{"message_id":12,"date":1700000000,"chat":{{"id":{user_id},"type":"private"}},"from":{{"id":{user_id},"is_bot":false,"first_name":"Test"}},"text":"🔥","entities":[{{"type":"custom_emoji","offset":0,"length":2,"custom_emoji_id":"{emoji_id}"}}]}}}}"#
    )
}

/// Update JSON: callback query on a bot PHOTO message, so navigation targets
/// the caption/media (editMessageMedia) instead of the text.
pub fn callback_update_on_rich(user_id: i64, data: &str) -> String {
    serde_json::json!({
        "update_id": 6,
        "callback_query": {
            "id": format!("cb-{data}"),
            "from": {"id": user_id, "is_bot": false, "first_name": "Test"},
            "message": {
                "message_id": 10,
                "date": 1_700_000_000,
                "chat": {"id": user_id, "type": "private"},
                "rich_message": {
                    "blocks": [{"type": "paragraph", "text": "menu"}]
                }
            },
            "chat_instance": "ci",
            "data": data
        }
    })
    .to_string()
}

pub fn callback_update_on_photo(user_id: i64, data: &str) -> String {
    format!(
        r#"{{"update_id":5,"callback_query":{{"id":"cb-{data}","from":{{"id":{user_id},"is_bot":false,"first_name":"Test"}},"message":{{"message_id":10,"date":1700000000,"chat":{{"id":{user_id},"type":"private"}},"photo":[{{"file_id":"p1","file_unique_id":"pu1","width":10,"height":10}}]}},"chat_instance":"ci","data":"{data}"}}}}"#
    )
}
