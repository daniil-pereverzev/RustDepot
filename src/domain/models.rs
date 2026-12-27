//! Core domain entities. Row-mapped with `sqlx::FromRow`; business rules live
//! in `services`, not here.

use sqlx::FromRow;

/// User role. Stored as TEXT in `users.role`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Owner,
    Admin,
    User,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Owner => "owner",
            Role::Admin => "admin",
            Role::User => "user",
        }
    }

    pub fn from_db(s: &str) -> Option<Self> {
        match s {
            "owner" => Some(Role::Owner),
            "admin" => Some(Role::Admin),
            "user" => Some(Role::User),
            _ => None,
        }
    }

    /// May manage catalog content (materials, categories, statuses, emoji).
    pub fn can_manage_content(self) -> bool {
        matches!(self, Role::Owner | Role::Admin)
    }

    /// May manage administrators and critical instance settings.
    pub fn is_owner(self) -> bool {
        matches!(self, Role::Owner)
    }
}

impl std::fmt::Display for Role {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl sqlx::Type<sqlx::Sqlite> for Role {
    fn type_info() -> sqlx::sqlite::SqliteTypeInfo {
        <&str as sqlx::Type<sqlx::Sqlite>>::type_info()
    }
}

impl<'r> sqlx::Decode<'r, sqlx::Sqlite> for Role {
    fn decode(
        value: sqlx::sqlite::SqliteValueRef<'r>,
    ) -> std::result::Result<Self, sqlx::error::BoxDynError> {
        let s = <&str as sqlx::Decode<sqlx::Sqlite>>::decode(value)?;
        Role::from_db(s).ok_or_else(|| format!("unknown role in database: {s:?}").into())
    }
}

#[derive(Debug, Clone, FromRow)]
pub struct User {
    pub id: i64,
    pub username: Option<String>,
    pub first_name: Option<String>,
    /// User-chosen locale; `None` means "use the instance default".
    pub locale: Option<String>,
    pub role: Role,
    pub is_blocked: bool,
    pub created_at: i64,
    pub last_seen_at: i64,
}

#[derive(Debug, Clone, FromRow)]
pub struct Category {
    pub id: i64,
    pub parent_id: Option<i64>,
    pub name: String,
    pub description: String,
    /// Telegram custom emoji id (TEXT), if assigned.
    pub icon_emoji_id: Option<String>,
    /// Banner image Telegram `file_id` (TEXT); NULL = use the instance-wide
    /// banner from settings.
    pub banner_file_id: Option<String>,
    pub position: i64,
    pub is_hidden: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Verification status (e.g. "Tested", "Broken"). Independent from the
/// publication state of a material.
#[derive(Debug, Clone, FromRow)]
pub struct Status {
    pub id: i64,
    pub name: String,
    pub icon_emoji_id: Option<String>,
    pub position: i64,
    pub created_at: i64,
}

#[derive(Debug, Clone, FromRow)]
pub struct Material {
    pub id: i64,
    pub title: String,
    pub description: String,
    pub version: Option<String>,
    pub status_id: Option<i64>,
    /// Publication state (separate from verification status).
    pub is_published: bool,
    pub published_at: Option<i64>,
    /// Number of files SENT by the bot (not confirmed client downloads).
    pub downloads: i64,
    /// Lowercased search corpus maintained by the service layer.
    pub search_index: String,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, FromRow)]
pub struct MediaFile {
    pub id: i64,
    pub material_id: i64,
    /// Telegram `file_id` (bot-specific).
    pub file_id: String,
    pub file_unique_id: String,
    pub file_name: Option<String>,
    pub mime_type: Option<String>,
    pub size_bytes: Option<i64>,
    /// document | photo | video | audio | animation | voice | ...
    pub kind: String,
    pub position: i64,
    pub created_at: i64,
}

#[derive(Debug, Clone, FromRow)]
pub struct Tag {
    pub id: i64,
    pub name: String,
}

/// A custom emoji imported from a sticker set.
#[derive(Debug, Clone, FromRow)]
pub struct CustomEmoji {
    /// Telegram `custom_emoji_id`, stored as TEXT.
    pub custom_emoji_id: String,
    pub set_name: String,
    pub fallback_emoji: Option<String>,
    pub label: String,
    pub position: i64,
    pub created_at: i64,
}

#[derive(Debug, Clone, FromRow)]
pub struct DialogRecord {
    pub user_id: i64,
    pub state: String,
    /// JSON payload of the dialog.
    pub data: String,
    pub updated_at: i64,
}

#[derive(Debug, Clone, FromRow)]
pub struct AuditEntry {
    pub id: i64,
    pub user_id: i64,
    pub action: String,
    pub target: String,
    /// ok | denied | error
    pub result: String,
    pub details: String,
    pub created_at: i64,
}

/// One row of a material-to-category link, optionally overriding the
/// verification status in that category context.
#[derive(Debug, Clone, FromRow)]
pub struct MaterialCategoryLink {
    pub material_id: i64,
    pub category_id: i64,
    pub status_id: Option<i64>,
}

/// A material as shown on a user-facing card: resolved status (per-link
/// override applied by the service), category names and file count.
#[derive(Debug, Clone)]
pub struct MaterialCard {
    pub material: Material,
    pub status_name: Option<String>,
    pub status_icon: Option<String>,
    pub category_names: Vec<String>,
    pub tag_names: Vec<String>,
    pub files: Vec<MediaFile>,
}

/// Category list entry with aggregated counters (admin views).
#[derive(Debug, Clone, FromRow)]
pub struct CategoryAdminView {
    pub id: i64,
    pub parent_id: Option<i64>,
    pub name: String,
    pub description: String,
    pub icon_emoji_id: Option<String>,
    pub banner_file_id: Option<String>,
    pub position: i64,
    pub is_hidden: bool,
    pub children_count: i64,
    pub materials_count: i64,
}

/// Current unix time in seconds (UTC).
pub fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}
