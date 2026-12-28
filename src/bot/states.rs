//! Dialog state machine (single system, AGENTS.md §5.8).
//! States are persisted in the `dialogs` table so admin wizards survive
//! restarts. This module is pure logic: no telegram types, no SQL.

use serde::{Deserialize, Serialize};

use crate::services::materials::MaterialDraft;

/// The dialog a user is currently in. Stored as a snake_case string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DialogState {
    /// User is entering a search query.
    SearchQuery,
    /// Search results are shown; keeps the query for pagination.
    SearchResults,
    /// Admin material creation wizard.
    MaterialNew,
    /// Admin is editing a text field of an existing material.
    MaterialEditText,
    /// Admin is toggling categories of an existing material.
    MaterialEditCategories,
    /// Admin is sending a file to attach to an existing material.
    MaterialAddFile,
    /// Admin is sending a file to replace an existing attachment.
    MaterialReplaceFile,
    /// Admin is entering a new category name.
    CategoryNew,
    /// Admin is editing a text field of a category.
    CategoryEditText,
    /// Admin is entering a new status name.
    StatusNew,
    /// Admin is renaming a status.
    StatusRename,
    /// Admin is entering a sticker set short name to import.
    EmojiImport,
    /// Admin is entering a label for a registry emoji.
    EmojiLabel,
    /// Admin is picking an icon for a category/status.
    IconPick,
    /// Owner is entering a telegram user id to promote.
    AdminAdd,
    /// Admin is entering a new value for a setting.
    SettingEdit,
    /// Admin is editing a greeting/footer value for one locale.
    LocalizationEdit,
    /// Admin is sending a banner photo for a category.
    CategoryBannerUpload,
    /// Admin is sending a banner photo for the instance-wide menu banner.
    BannerUpload,
    /// Owner is searching the Telegram chat list for a new import source.
    ImporterChatSearch,
    /// Owner is entering an import interval (seconds) for a source.
    ImporterScheduleInterval,
    /// Owner is entering a daily run time (HH:MM UTC) for a source.
    ImporterScheduleDaily,
    /// Owner is entering the AI provider model name.
    ImporterAiModel,
    /// Owner is entering the daily AI budget (USD cents).
    ImporterAiBudget,
    /// Owner is entering the daily AI request cap.
    ImporterAiRequests,
    /// Owner is editing the template field-alias map (JSON).
    ImporterAliases,
    /// Owner is entering the storage chat id for re-uploaded attachments.
    ImporterStorageChat,
}

impl DialogState {
    pub fn as_str(self) -> String {
        serde_json::to_string(&self).unwrap_or_else(|_| "\"unknown\"".to_string())
    }

    pub fn parse(raw: &str) -> Option<Self> {
        serde_json::from_str(raw).ok()
    }
}

/// Steps of the material creation wizard, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MaterialStep {
    Categories,
    Files,
    Title,
    Description,
    Version,
    Status,
    Tags,
    Preview,
}

impl MaterialStep {
    pub const ORDER: [MaterialStep; 8] = [
        MaterialStep::Categories,
        MaterialStep::Files,
        MaterialStep::Title,
        MaterialStep::Description,
        MaterialStep::Version,
        MaterialStep::Status,
        MaterialStep::Tags,
        MaterialStep::Preview,
    ];

    pub fn index(self) -> usize {
        Self::ORDER.iter().position(|s| *s == self).unwrap_or(0)
    }

    pub fn next(self) -> Option<MaterialStep> {
        Self::ORDER.get(self.index() + 1).copied()
    }

    pub fn prev(self) -> Option<MaterialStep> {
        if self.index() == 0 {
            None
        } else {
            Self::ORDER.get(self.index() - 1).copied()
        }
    }

    /// Steps that are completed by free-text input.
    pub fn is_text_input(self) -> bool {
        matches!(
            self,
            MaterialStep::Title
                | MaterialStep::Description
                | MaterialStep::Version
                | MaterialStep::Tags
        )
    }
}

/// Payload of the material wizard dialog.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MaterialNewData {
    pub draft: MaterialDraft,
    pub step: MaterialStep,
}

impl MaterialNewData {
    pub fn new() -> Self {
        Self {
            draft: MaterialDraft::default(),
            step: MaterialStep::Categories,
        }
    }
}

impl Default for MaterialNewData {
    fn default() -> Self {
        Self::new()
    }
}

/// Payload: search query (for results pagination).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchData {
    pub query: String,
}

/// Text fields editable on an existing material.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MaterialTextField {
    Title,
    Description,
    Version,
    Tags,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MaterialEditData {
    pub material_id: i64,
    pub field: MaterialTextField,
}

/// Payload: category toggling for an existing material.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MaterialCatEditData {
    pub material_id: i64,
    pub selected: Vec<i64>,
}

/// Generic single-id payload.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IdData {
    pub id: i64,
}

/// Payload for the replace-file dialog: which attachment of which material.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplaceFileData {
    pub material_id: i64,
    pub file_id: i64,
}

/// Payload for the category banner upload dialog.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CategoryBannerData {
    pub category_id: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CategoryNewData {
    pub parent_id: Option<i64>,
}

/// Text fields editable on a category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CategoryTextField {
    Name,
    Description,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CategoryEditData {
    pub category_id: i64,
    pub field: CategoryTextField,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmojiLabelData {
    /// Index in the ordered registry list (kept small for callback data).
    pub index: usize,
}

/// What an icon pick applies to.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IconTarget {
    Category(i64),
    Status(i64),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IconPickData {
    pub target: IconTarget,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SettingEditData {
    pub key: String,
}

/// Payload for a persisted per-locale greeting/footer edit dialog.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalizationEditData {
    pub locale: String,
    pub key: String,
}

/// Payload of the importer chat-search dialog (keeps the result page).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImporterChatSearchData {
    pub page: u32,
}

/// Payload of the importer schedule dialogs (which source is being set).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImporterSourceData {
    pub source_id: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_roundtrip() {
        for state in [
            DialogState::SearchQuery,
            DialogState::MaterialNew,
            DialogState::MaterialReplaceFile,
            DialogState::IconPick,
            DialogState::LocalizationEdit,
            DialogState::BannerUpload,
            DialogState::ImporterChatSearch,
            DialogState::ImporterScheduleInterval,
            DialogState::ImporterScheduleDaily,
            DialogState::ImporterAiModel,
            DialogState::ImporterAiBudget,
            DialogState::ImporterAiRequests,
            DialogState::ImporterAliases,
            DialogState::ImporterStorageChat,
        ] {
            let raw = state.as_str();
            assert_eq!(DialogState::parse(&raw), Some(state));
        }
        assert_eq!(DialogState::parse("\"nope\""), None);
        assert_eq!(DialogState::parse("garbage"), None);
    }

    #[test]
    fn step_navigation() {
        assert_eq!(MaterialStep::Categories.prev(), None);
        assert_eq!(MaterialStep::Categories.next(), Some(MaterialStep::Files));
        assert_eq!(MaterialStep::Preview.next(), None);
        assert_eq!(MaterialStep::Preview.prev(), Some(MaterialStep::Tags));
        assert!(MaterialStep::Title.is_text_input());
        assert!(!MaterialStep::Categories.is_text_input());
    }

    #[test]
    fn wizard_payload_roundtrip() {
        let mut data = MaterialNewData::new();
        data.draft.title = Some("Test".to_string());
        data.step = MaterialStep::Preview;
        let json = serde_json::to_string(&data).unwrap();
        let back: MaterialNewData = serde_json::from_str(&json).unwrap();
        assert_eq!(back.draft.title.as_deref(), Some("Test"));
        assert_eq!(back.step, MaterialStep::Preview);
    }
}
