//! Keyboards for the Modules section and the Importer module screens.
//!
//! Part of the single keyboard system (AGENTS.md §5.2): every button is
//! built by `Kb` through the shared callback codec. Action is always
//! `a_imp`; the operation lives in the first argument.

use telers::types::InlineKeyboardMarkup;
use telers::utils::keyboard::InlineKeyboardBuilder;

use super::{Kb, cb};
use crate::domain::importer::{ImportItem, ImportRun, ImportSource, ItemStatus, ScheduleValue};
use crate::modules::ModuleStatus;
use crate::services::catalog::Page;
use crate::services::importer::ImporterSettings;

/// Page size of the importer list screens.
pub const IMPORTER_PAGE_SIZE: i64 = 8;

fn id_str(id: i64) -> String {
    id.to_string()
}

impl Kb<'_> {
    /// Modules overview: one row per registered module.
    pub fn admin_modules(&self, statuses: &[ModuleStatus]) -> InlineKeyboardMarkup {
        let mut builder = InlineKeyboardBuilder::new();
        for status in statuses {
            let label = format!(
                "{} [{}]",
                self.r.t(status.descriptor.name_key),
                self.r
                    .t(&format!("admin.modules.st.{}", status.state.as_str()))
            );
            builder = builder.row([self.plain(label, cb("a_mods", &[status.descriptor.id]))]);
        }
        builder = builder.row([self.back_button(cb("a_menu", &[]))]);
        builder.as_markup()
    }

    /// Importer overview screen.
    pub fn importer_overview(
        &self,
        enabled: bool,
        running: bool,
        auto_publish: bool,
    ) -> InlineKeyboardMarkup {
        let mut builder = InlineKeyboardBuilder::new();
        let (key, op) = if enabled {
            ("admin.imp.disable", "off")
        } else {
            ("admin.imp.enable", "on")
        };
        builder = builder.row([self.plain(self.r.t(key), cb("a_imp", &[op]))]);
        let autopub_key = if auto_publish {
            "admin.imp.autopub_on"
        } else {
            "admin.imp.autopub_off"
        };
        builder = builder.row([self.plain(self.r.t(autopub_key), cb("a_imp", &["aptog"]))]);
        builder =
            builder.row([self.plain(self.r.t("admin.imp.account"), cb("a_imp", &["account"]))]);
        builder =
            builder.row([self.plain(self.r.t("admin.imp.sources"), cb("a_imp", &["src", "0"]))]);
        builder = builder.row([self.plain(self.r.t("admin.imp.ai"), cb("a_imp", &["ai"]))]);
        builder =
            builder.row([self.plain(self.r.t("admin.imp.storage"), cb("a_imp", &["storage"]))]);
        builder = builder.row([self.plain(self.r.t("admin.imp.aliases"), cb("a_imp", &["alias"]))]);
        builder = builder.row([self.plain(self.r.t("admin.imp.stats"), cb("a_imp", &["stats"]))]);
        let _ = running;
        builder = builder.row([self.back_button(cb("a_menu", &[]))]);
        builder.as_markup()
    }

    /// Sources list with pager and the add button.
    pub fn importer_sources(&self, sources: &[ImportSource], page: &Page) -> InlineKeyboardMarkup {
        let mut builder = InlineKeyboardBuilder::new();
        for source in sources {
            let id = id_str(source.id);
            let mark = if source.enabled { "▶" } else { "⏸" };
            builder = builder.row([self.plain(
                format!("{mark} {}", source.display_name()),
                cb("a_imp", &["s", &id]),
            )]);
        }
        let pager = self.pager(page, |p| cb("a_imp", &["src", &p.to_string()]));
        if !pager.is_empty() {
            builder = builder.row(pager);
        }
        builder =
            builder.row([self.plain(self.r.t("admin.imp.add_source"), cb("a_imp", &["new", "0"]))]);
        builder = builder.row([self.back_button(cb("a_imp", &[]))]);
        builder.as_markup()
    }

    /// Chat picker of the source wizard (Telegram dialogs of the account).
    pub fn importer_chat_picker(
        &self,
        chats: &[crate::modules::importer::sources::SourceChat],
        page: &Page,
        searching: bool,
    ) -> InlineKeyboardMarkup {
        let mut builder = InlineKeyboardBuilder::new();
        for chat in chats {
            let id = id_str(chat.id);
            let kind = if chat.is_forum {
                self.r.t("admin.imp.kind_forum")
            } else if chat.is_channel {
                self.r.t("admin.imp.kind_channel")
            } else {
                self.r.t("admin.imp.kind_chat")
            };
            builder = builder.row([self.plain(
                format!("{} {}", chat.title, kind),
                cb("a_imp", &["chat", &id]),
            )]);
        }
        let pager = self.pager(page, |p| cb("a_imp", &["new", &p.to_string()]));
        if !pager.is_empty() {
            builder = builder.row(pager);
        }
        let search_label = if searching {
            self.r.t("admin.imp.search_reset")
        } else {
            self.r.t("admin.imp.search_chats")
        };
        builder = builder.row([self.plain(search_label, cb("a_imp", &["q"]))]);
        builder = builder.row([self.back_button(cb("a_imp", &["src", "0"]))]);
        builder.as_markup()
    }

    /// Topic picker of the source wizard for one chat.
    pub fn importer_topic_picker(
        &self,
        chat_id: i64,
        topics: &[crate::modules::importer::sources::SourceTopic],
    ) -> InlineKeyboardMarkup {
        let mut builder = InlineKeyboardBuilder::new();
        let chat = id_str(chat_id);
        builder = builder.row([self.plain(
            self.r.t("admin.imp.whole_chat"),
            cb("a_imp", &["topic", &chat, "-"]),
        )]);
        for topic in topics {
            let tid = id_str(topic.id);
            builder = builder
                .row([self.plain(topic.title.clone(), cb("a_imp", &["topic", &chat, &tid]))]);
        }
        builder = builder.row([self.back_button(cb("a_imp", &["new", "0"]))]);
        builder.as_markup()
    }

    /// Source detail screen.
    pub fn importer_source_card(
        &self,
        source: &ImportSource,
        running: bool,
    ) -> InlineKeyboardMarkup {
        let mut builder = InlineKeyboardBuilder::new();
        let id = id_str(source.id);
        // Parser mode: one button per mode; the active one is marked in the
        // text view, callbacks stay tiny.
        builder = builder.row([
            self.plain(
                self.r.t("admin.imp.mode_template"),
                cb("a_imp", &["mode", &id, "template"]),
            ),
            self.plain(
                self.r.t("admin.imp.mode_ai"),
                cb("a_imp", &["mode", &id, "ai"]),
            ),
            self.plain(
                self.r.t("admin.imp.mode_auto"),
                cb("a_imp", &["mode", &id, "auto"]),
            ),
        ]);
        builder = builder.row([self.plain(
            self.r.tf(
                "admin.imp.schedule",
                &[("value", &self.schedule_label(source.schedule()))],
            ),
            cb("a_imp", &["sched", &id]),
        )]);
        let toggle_key = if source.enabled {
            "admin.imp.source_disable"
        } else {
            "admin.imp.source_enable"
        };
        let ai_key = if source.allow_ai {
            "admin.imp.ai_consent_on"
        } else {
            "admin.imp.ai_consent_off"
        };
        builder = builder.row([
            self.plain(self.r.t(toggle_key), cb("a_imp", &["etog", &id])),
            self.plain(self.r.t(ai_key), cb("a_imp", &["atog", &id])),
        ]);
        if running {
            builder =
                builder.row([self.plain(self.r.t("admin.imp.stop"), cb("a_imp", &["stop", &id]))]);
        } else {
            builder =
                builder.row([self.plain(self.r.t("admin.imp.run"), cb("a_imp", &["run", &id]))]);
        }
        builder = builder.row([self.plain(
            self.r.t("admin.imp.check_access"),
            cb("a_imp", &["check", &id]),
        )]);
        builder = builder.row([
            self.plain(self.r.t("admin.imp.rescan"), cb("a_imp", &["rescan", &id])),
            self.plain(
                self.r.t("admin.imp.retry_skipped"),
                cb("a_imp", &["retryskip", &id]),
            ),
        ]);
        builder = builder.row([
            self.plain(self.r.t("admin.imp.runs"), cb("a_imp", &["runs", &id, "0"])),
            self.plain(
                self.r.t("admin.imp.items"),
                cb("a_imp", &["items", &id, "0"]),
            ),
        ]);
        builder = builder.row([self.plain(
            self.r.t("admin.imp.errors"),
            cb("a_imp", &["errs", &id, "0"]),
        )]);
        builder = builder.row([self.plain(self.r.t("admin.delete"), cb("a_imp", &["del", &id]))]);
        builder = builder.row([self.back_button(cb("a_imp", &["src", "0"]))]);
        builder.as_markup()
    }

    /// Schedule screen of one source.
    pub fn importer_schedule(&self, source: &ImportSource) -> InlineKeyboardMarkup {
        let mut builder = InlineKeyboardBuilder::new();
        let id = id_str(source.id);
        builder = builder.row([self.plain(
            self.r.t("admin.imp.sched_manual"),
            cb("a_imp", &["schedmd", &id]),
        )]);
        builder = builder.row([
            self.plain(
                self.r.t("admin.imp.sched_interval"),
                cb("a_imp", &["schedi", &id]),
            ),
            self.plain(
                self.r.t("admin.imp.sched_daily"),
                cb("a_imp", &["schedd", &id]),
            ),
        ]);
        builder = builder.row([self.back_button(cb("a_imp", &["s", &id]))]);
        builder.as_markup()
    }

    /// AI provider settings (owner).
    pub fn importer_ai(&self, settings: &ImporterSettings, has_key: bool) -> InlineKeyboardMarkup {
        let mut builder = InlineKeyboardBuilder::new();
        let toggle_key = if settings.ai_enabled {
            "admin.imp.ai_disable"
        } else {
            "admin.imp.ai_enable"
        };
        builder = builder.row([self.plain(self.r.t(toggle_key), cb("a_imp", &["aitog"]))]);
        builder = builder.row([self.plain(
            self.r
                .tf("admin.imp.ai_model", &[("model", &settings.ai_model)]),
            cb("a_imp", &["aim"]),
        )]);
        builder = builder.row([self.plain(
            self.r.tf(
                "admin.imp.ai_budget",
                &[("cents", &settings.ai_daily_budget_cents.to_string())],
            ),
            cb("a_imp", &["aib"]),
        )]);
        builder = builder.row([self.plain(
            self.r.tf(
                "admin.imp.ai_requests",
                &[("n", &settings.ai_max_requests_per_day.to_string())],
            ),
            cb("a_imp", &["air"]),
        )]);
        if !has_key {
            builder =
                builder.row([self.plain(self.r.t("admin.imp.ai_no_key"), "rd.noop".to_string())]);
        }
        builder = builder.row([self.back_button(cb("a_imp", &[]))]);
        builder.as_markup()
    }

    /// Storage chat settings screen (owner).
    pub fn importer_storage(&self, configured: bool) -> InlineKeyboardMarkup {
        let mut builder = InlineKeyboardBuilder::new();
        builder =
            builder.row([self.plain(self.r.t("admin.imp.storage_set"), cb("a_imp", &["storset"]))]);
        if configured {
            builder = builder.row([self.plain(
                self.r.t("admin.imp.storage_reset"),
                cb("a_imp", &["storclr"]),
            )]);
        }
        builder = builder.row([self.back_button(cb("a_imp", &[]))]);
        builder.as_markup()
    }

    /// Template alias map screen.
    pub fn importer_aliases(&self, customized: bool) -> InlineKeyboardMarkup {
        let mut builder = InlineKeyboardBuilder::new();
        builder =
            builder.row([self.plain(self.r.t("admin.imp.aliases_edit"), cb("a_imp", &["aliase"]))]);
        if customized {
            builder = builder.row([self.plain(
                self.r.t("admin.imp.aliases_reset"),
                cb("a_imp", &["aliasr"]),
            )]);
        }
        builder = builder.row([self.back_button(cb("a_imp", &[]))]);
        builder.as_markup()
    }

    /// Run history of one source.
    pub fn importer_runs(
        &self,
        source_id: i64,
        runs: &[ImportRun],
        page: &Page,
    ) -> InlineKeyboardMarkup {
        let mut builder = InlineKeyboardBuilder::new();
        for run in runs {
            let status = self
                .r
                .t(&format!("admin.imp.run_{}", run.status().as_str()));
            let label = format!(
                "#{} {} {} ({}/{}/{}/{})",
                run.id,
                status,
                self.r
                    .t(&format!("admin.imp.trig_{}", run.trigger().as_str())),
                run.fetched,
                run.imported,
                run.skipped,
                run.failed
            );
            let rid = id_str(run.id);
            builder = builder.row([self.plain(label, cb("a_imp", &["rund", &rid]))]);
        }
        let sid = id_str(source_id);
        let pager = self.pager(page, |p| cb("a_imp", &["runs", &sid, &p.to_string()]));
        if !pager.is_empty() {
            builder = builder.row(pager);
        }
        builder = builder.row([self.back_button(cb("a_imp", &["s", &sid]))]);
        builder.as_markup()
    }

    /// Item list of one source (drafts / errors). `op` is `items` or `errs`.
    pub fn importer_items(
        &self,
        source_id: i64,
        items: &[ImportItem],
        page: &Page,
        op: &str,
    ) -> InlineKeyboardMarkup {
        let mut builder = InlineKeyboardBuilder::new();
        let sid = id_str(source_id);
        for item in items {
            let status = self
                .r
                .t(&format!("admin.imp.item_{}", item.status().as_str()));
            let mut label = format!("#{} {}", item.source_message_id, status);
            if !item.error.is_empty() {
                label.push_str(&format!(" — {}", item.error));
            }
            let callback = match item.material_id {
                Some(material_id) => cb("a_mat", &[&id_str(material_id)]),
                None => "rd.noop".to_string(),
            };
            let mut row = vec![self.plain(label, callback)];
            // Explicit admin retry: failed/skipped items and imported items
            // whose material was deleted (never a live linked material).
            // Callback budget: op + 2 args (codec MAX_ARGS = 3).
            let retryable = item.status() != ItemStatus::Pending
                && !(item.status() == ItemStatus::Imported && item.material_id.is_some());
            if retryable {
                let iid = id_str(item.id);
                row.push(self.plain(
                    self.r.t("admin.imp.retry_button"),
                    cb("a_imp", &["retry", &iid, &sid]),
                ));
            }
            builder = builder.row(row);
        }
        let pager = self.pager(page, |p| cb("a_imp", &[op, &sid, &p.to_string()]));
        if !pager.is_empty() {
            builder = builder.row(pager);
        }
        builder = builder.row([self.back_button(cb("a_imp", &["s", &sid]))]);
        builder.as_markup()
    }

    fn schedule_label(&self, schedule: ScheduleValue) -> String {
        match schedule {
            ScheduleValue::Manual => self.r.t("admin.imp.sched_manual"),
            ScheduleValue::Interval(secs) => self.r.tf(
                "admin.imp.sched_interval_value",
                &[("secs", &secs.to_string())],
            ),
            ScheduleValue::Daily(minutes) => self.r.tf(
                "admin.imp.sched_daily_value",
                &[("time", &format!("{:02}:{:02}", minutes / 60, minutes % 60))],
            ),
        }
    }
}
