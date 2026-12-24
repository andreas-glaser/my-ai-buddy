//! The Stats section: what the app has done so far, as tiles, a feature
//! breakdown, and focused fact lists. Reads `stats.json` when the section opens
//! and after each finished job.

use eframe::egui::{self, CornerRadius, RichText, Sense, Stroke, Ui, Vec2};

use super::history_view::format_duration;
use super::languages;
use super::task::Task;
use super::theme::{self, Tint};
use super::widgets;
use crate::audio_file;
use crate::engine::Shared;
use crate::history::unix_now;
use crate::i18n;
use crate::stats::{self, Stats, Store};

pub struct StatsView {
    load: Task<Result<Stats, String>>,
    reset: Task<Result<(), String>>,
    stats: Option<Stats>,
    error: Option<String>,
    /// The data revision the shown stats were read at.
    loaded_rev: Option<u64>,
    confirm_reset: bool,
}

impl StatsView {
    pub fn new() -> Self {
        Self {
            load: Task::idle(),
            reset: Task::idle(),
            stats: None,
            error: None,
            loaded_rev: None,
            confirm_reset: false,
        }
    }

    /// Collects finished reads and resets. Runs every frame.
    pub fn poll(&mut self, shared: &Shared) {
        if let Some(result) = self
            .load
            .poll_or(|| Err(i18n::t("history.stats.errors.load_stopped").into()))
        {
            match result {
                Ok(stats) => {
                    self.stats = Some(stats);
                    self.error = None;
                }
                Err(e) => self.error = Some(e),
            }
        }
        if let Some(result) = self
            .reset
            .poll_or(|| Err(i18n::t("history.stats.errors.reset_stopped").into()))
        {
            if let Err(e) = result {
                self.error = Some(e);
            }
            shared.bump_data_rev();
        }
    }

    /// Forgets the numbers held in memory; they are read again on the next visit.
    pub fn release(&mut self) {
        self.stats = None;
        self.loaded_rev = None;
        self.confirm_reset = false;
    }

    pub fn show(&mut self, ui: &mut Ui, shared: &Shared) {
        let rev = shared.data_rev();
        if !self.load.running() && !self.reset.running() && self.loaded_rev != Some(rev) {
            self.loaded_rev = Some(rev);
            self.load
                .spawn(ui.ctx(), || Store::open().and_then(|s| s.load()));
        }
        if let Some(error) = &self.error {
            widgets::error(ui, error);
            ui.add_space(8.0);
        }
        let Some(stats) = self.stats.clone() else {
            if self.error.is_none() {
                widgets::busy_label(ui, i18n::t("history.stats.counting"));
            }
            self.footer(ui, None);
            return;
        };
        if stats.jobs() == 0 {
            ui.add(
                egui::Label::new(
                    RichText::new(i18n::t("history.stats.empty")).color(theme::muted(ui)),
                )
                .wrap(),
            );
            ui.add_space(18.0);
        } else {
            let now = unix_now();
            tiles(ui, &hero_tiles(&stats, now));
            ui.add_space(8.0);
            feature_breakdown(ui, &feature_rows(&stats), stats.jobs());
            facts(
                ui,
                i18n::t("history.stats.sections.launcher_and_commands"),
                &launcher_facts(&stats),
            );
            facts(ui, i18n::t("history.kinds.inbox"), &inbox_facts(&stats));
            facts(
                ui,
                i18n::t("history.stats.sections.images"),
                &image_facts(&stats),
            );
            facts(
                ui,
                i18n::t("history.stats.sections.screenshots"),
                &screenshot_facts(&stats),
            );
            facts(
                ui,
                i18n::t("history.stats.sections.read_aloud"),
                &read_aloud_facts(&stats),
            );
            facts(
                ui,
                i18n::t("history.stats.sections.speed"),
                &speed_facts(&stats),
            );
            facts(
                ui,
                i18n::t("history.stats.sections.words_and_tokens"),
                &word_facts(&stats),
            );
            facts(
                ui,
                i18n::t("history.stats.sections.favorites"),
                &favorite_facts(&stats),
            );
            facts(
                ui,
                i18n::t("history.stats.sections.fun_facts"),
                &fun_facts(&stats),
            );
        }
        self.footer(ui, Some(&stats));
    }

    /// How long it has counted and what it keeps, with Reset on the right once
    /// there is something to reset. The text wraps in the room the button leaves.
    fn footer(&mut self, ui: &mut Ui, stats: Option<&Stats>) {
        let since = stats
            .filter(|s| s.since > 0)
            .map(|s| counting_for(unix_now(), s.since))
            .unwrap_or_else(|| i18n::t("history.stats.footer.from_next_job").into());
        let text = RichText::new(i18n::tf(
            "history.stats.footer.privacy",
            &[("since", &since)],
        ))
        .small()
        .color(theme::muted(ui));
        let any = stats.is_some_and(|s| s.jobs() > 0);
        let row = egui::vec2(ui.available_width(), 0.0);
        ui.allocate_ui_with_layout(
            row,
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| {
                if any || self.confirm_reset {
                    self.reset_controls(ui);
                    ui.add_space(12.0);
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.add(egui::Label::new(text).wrap());
                });
            },
        );
        ui.add_space(16.0);
    }

    fn reset_controls(&mut self, ui: &mut Ui) {
        if self.confirm_reset {
            if ui.button(i18n::t("history.confirm.no")).clicked() {
                self.confirm_reset = false;
            }
            if widgets::danger_button(ui, i18n::t("history.stats.confirm.yes_reset")).clicked() {
                self.confirm_reset = false;
                self.stats = Some(Stats::default());
                self.reset
                    .spawn(ui.ctx(), || Store::open().and_then(|s| s.reset()));
            }
            ui.label(i18n::t("history.stats.confirm.reset_all"));
        } else if ui
            .add_enabled_ui(!self.reset.running(), |ui| {
                widgets::icon_danger_button(
                    ui,
                    widgets::Icon::Trash,
                    i18n::t("history.stats.actions.reset_stats"),
                )
            })
            .inner
            .clicked()
        {
            self.confirm_reset = true;
        }
    }
}

/// Whole days elapsed since `since` (0 on the first day or when `since == 0`).
fn elapsed_days(now: u64, since: u64) -> u64 {
    if since == 0 {
        0
    } else {
        now.saturating_sub(since) / 86_400
    }
}

/// "Counting since today", "Counting for 1 day", "Counting for 23 days".
fn counting_for(now: u64, since: u64) -> String {
    match now.saturating_sub(since) / 86_400 {
        0 => i18n::t("history.stats.footer.since_today").into(),
        days => i18n::tp("history.stats.footer.counting_for", days, &[]),
    }
}

/// A big number with its caption and a muted detail line.
struct Tile {
    value: String,
    label: &'static str,
    detail: String,
}

/// One feature in the "By feature" breakdown.
#[derive(Debug, PartialEq, Eq)]
struct FeatureRow {
    label: &'static str,
    tint: Tint,
    count: u64,
    detail: String,
}

/// A named fact for the lists under the tiles.
type Fact = (&'static str, String);

#[cfg(test)]
fn plural(count: u64, one: &str, many: &str) -> String {
    format!(
        "{} {}",
        group_digits(count),
        if count == 1 { one } else { many }
    )
}

/// 1234567 as "1,234,567" (or "1.234.567" in German).
pub fn group_digits(n: u64) -> String {
    i18n::format_number(n)
}

/// A long span in the largest sensible units: "2 h 05 min", "12 min", "45 s".
pub fn format_span(ms: u64) -> String {
    let secs = ms / 1000;
    match secs {
        0..60 => i18n::tf("history.units.seconds", &[("value", &secs.to_string())]),
        60..3600 => i18n::tf(
            "history.units.minutes",
            &[("value", &i18n::format_number(secs / 60))],
        ),
        _ => i18n::tf(
            "history.units.hours_minutes",
            &[
                ("hours", &i18n::format_number(secs / 3600)),
                ("minutes", &format!("{:02}", secs / 60 % 60)),
            ],
        ),
    }
}

/// Large counts compactly: 950, 12.3k, 4.1M.
pub fn compact(n: u64) -> String {
    match n {
        0..10_000 => i18n::format_number(n),
        10_000..1_000_000 => {
            let value = i18n::format_decimal(n as f64 / 1e3, 1);
            i18n::tf("history.units.compact_k", &[("value", &value)])
        }
        _ => {
            let value = i18n::format_decimal(n as f64 / 1e6, 1);
            i18n::tf("history.units.compact_m", &[("value", &value)])
        }
    }
}

fn format_share(count: u64, total: u64) -> String {
    if count == 0 || total == 0 {
        return String::new();
    }
    let pct = (count * 100 + total / 2) / total;
    if pct == 0 {
        i18n::t("history.stats.share_lt_one").into()
    } else {
        i18n::tf(
            "history.stats.share_pct",
            &[("pct", &i18n::format_number(pct))],
        )
    }
}

fn daily_rate(jobs: u64, days: u64) -> String {
    let per_day = jobs as f64 / days as f64;
    let rate = if per_day >= 10.0 {
        i18n::format_decimal(per_day, 0)
    } else {
        i18n::format_decimal(per_day, 1)
    };
    i18n::tf("history.stats.per_day", &[("rate", &rate)])
}

fn hero_tiles(s: &Stats, now: u64) -> [Tile; 4] {
    let written_detail = if s.characters_written > 0 {
        i18n::tf(
            "history.stats.hero.characters",
            &[("count", &compact(s.characters_written))],
        )
    } else {
        i18n::t("history.stats.hero.written_fallback").into()
    };
    let wpm = i18n::format_number(stats::TYPING_WPM);
    let saved_detail = match s.typing_speedup() {
        Some(speedup) => {
            let speedup = i18n::format_decimal(speedup, 1);
            i18n::tf(
                "history.stats.hero.speedup",
                &[("speedup", &speedup), ("wpm", &wpm)],
            )
        }
        None => i18n::tf("history.stats.hero.vs_typing", &[("wpm", &wpm)]),
    };
    let talked_detail = if s.longest_recording_ms > 0 {
        let duration = format_duration(s.longest_recording_ms, 1);
        i18n::tf("history.stats.hero.longest", &[("duration", &duration)])
    } else {
        i18n::t("history.stats.hero.no_recordings").into()
    };
    let features = i18n::format_number(s.active_features());
    let days = elapsed_days(now, s.since);
    let jobs_detail = if days >= 1 {
        let rate = daily_rate(s.jobs(), days);
        i18n::tf(
            "history.stats.hero.jobs_with_rate",
            &[("rate", &rate), ("used", &features)],
        )
    } else {
        i18n::tf(
            "history.stats.hero.jobs_features_only",
            &[("used", &features)],
        )
    };
    [
        Tile {
            value: compact(s.words_written),
            label: i18n::t("history.stats.hero.words_written_label"),
            detail: written_detail,
        },
        Tile {
            value: format_span(s.time_saved_ms()),
            label: i18n::t("history.stats.hero.time_saved_label"),
            detail: saved_detail,
        },
        Tile {
            value: format_span(s.audio_ms),
            label: i18n::t("history.stats.hero.talked_label"),
            detail: talked_detail,
        },
        Tile {
            value: group_digits(s.jobs()),
            label: i18n::t("history.stats.hero.jobs_done_label"),
            detail: jobs_detail,
        },
    ]
}

fn join_parts(parts: &[String], fallback: &str) -> String {
    if parts.is_empty() {
        fallback.into()
    } else {
        parts.join(" \u{b7} ")
    }
}

/// All 11 features ordered by most used first, keeping canonical order on ties.
fn feature_rows(s: &Stats) -> [FeatureRow; 11] {
    let not_used = || i18n::t("history.stats.feature.not_used").into();
    let launcher_detail = if s.launcher_runs == 0 && s.launcher_ai_asks == 0 {
        not_used()
    } else {
        let mut parts = Vec::new();
        let app_moves = s.launcher_apps_launched + s.launcher_apps_switched;
        if app_moves > 0 {
            parts.push(i18n::tp("history.stats.units.apps", app_moves, &[]));
        }
        if s.launcher_apps_closed > 0 {
            parts.push(i18n::tf(
                "history.stats.feature.closed",
                &[("count", &group_digits(s.launcher_apps_closed))],
            ));
        }
        if s.launcher_volume_changes > 0 {
            parts.push(i18n::tf(
                "history.stats.feature.volume",
                &[("count", &group_digits(s.launcher_volume_changes))],
            ));
        }
        if s.launcher_ai_asks > 0 {
            parts.push(i18n::tf(
                "history.stats.feature.quick_ai",
                &[("count", &group_digits(s.launcher_ai_asks))],
            ));
        }
        join_parts(&parts, i18n::t("history.stats.feature.launcher_fallback"))
    };

    let voice_cmd_detail = if s.voice_commands == 0 {
        not_used()
    } else {
        let mut parts = Vec::new();
        if s.voice_commands_local > 0 {
            parts.push(i18n::tf(
                "history.stats.feature.instant",
                &[("count", &group_digits(s.voice_commands_local))],
            ));
        }
        if s.voice_commands_llm > 0 {
            parts.push(i18n::tf(
                "history.stats.feature.ai_routed",
                &[("count", &group_digits(s.voice_commands_llm))],
            ));
        }
        join_parts(&parts, i18n::t("history.stats.feature.voice_cmd_fallback"))
    };

    let dictation_detail = if s.dictations == 0 {
        not_used()
    } else {
        let mut parts = Vec::new();
        let words = if s.dictation_words > 0 {
            s.dictation_words
        } else if s.translations == 0 {
            s.words_written
        } else {
            0
        };
        if words > 0 {
            parts.push(i18n::tf(
                "history.stats.feature.words_compact",
                &[("count", &compact(words))],
            ));
        }
        if s.words_tidied > 0 {
            parts.push(i18n::tf(
                "history.stats.feature.tidied_compact",
                &[("count", &compact(s.words_tidied))],
            ));
        }
        join_parts(&parts, i18n::t("history.stats.feature.dictation_fallback"))
    };

    let translate_detail = if s.translations == 0 {
        not_used()
    } else {
        let mut parts = Vec::new();
        if s.translation_words > 0 {
            parts.push(i18n::tf(
                "history.stats.feature.words_compact",
                &[("count", &compact(s.translation_words))],
            ));
        }
        if let Some((lang, _)) = stats::favorite(&s.languages) {
            let localized = languages::display_name_for_english_name(lang);
            parts.push(i18n::tf(
                "history.stats.feature.top_lang",
                &[("language", &localized)],
            ));
        }
        join_parts(&parts, i18n::t("history.stats.feature.translate_fallback"))
    };

    let ask_detail = if s.questions == 0 {
        not_used()
    } else {
        let mut parts = Vec::new();
        if s.answer_words > 0 {
            parts.push(i18n::tf(
                "history.stats.feature.words_in_answers",
                &[("count", &compact(s.answer_words))],
            ));
        }
        if s.launcher_ai_asks > 0 {
            parts.push(i18n::tf(
                "history.stats.feature.from_launcher",
                &[("count", &group_digits(s.launcher_ai_asks))],
            ));
        }
        join_parts(&parts, i18n::t("history.stats.feature.ask_fallback"))
    };

    let polish_detail = if s.polishes == 0 {
        not_used()
    } else {
        let mut parts = Vec::new();
        if s.polish_words > 0 {
            parts.push(i18n::tf(
                "history.stats.feature.words_polished",
                &[("count", &compact(s.polish_words))],
            ));
        }
        if s.voice_edits > 0 {
            parts.push(i18n::tf(
                "history.stats.feature.by_voice",
                &[("count", &group_digits(s.voice_edits))],
            ));
        }
        join_parts(&parts, i18n::t("history.stats.feature.polish_fallback"))
    };

    let inbox_detail = if s.inbox_notes == 0 {
        not_used()
    } else {
        let mut parts = Vec::new();
        if s.inbox_voice_notes > 0 {
            parts.push(i18n::tf(
                "history.stats.feature.voice_count",
                &[("count", &group_digits(s.inbox_voice_notes))],
            ));
        }
        if s.inbox_words > 0 {
            parts.push(i18n::tf(
                "history.stats.feature.words_compact",
                &[("count", &compact(s.inbox_words))],
            ));
        }
        if s.inbox_archived > 0 {
            parts.push(i18n::tf(
                "history.stats.feature.done_count",
                &[("count", &group_digits(s.inbox_archived))],
            ));
        }
        join_parts(&parts, i18n::t("history.stats.feature.inbox_fallback"))
    };

    let image_detail = if s.images == 0 {
        not_used()
    } else {
        let mut parts = Vec::new();
        if s.image_pictures > 0 {
            parts.push(i18n::tp(
                "history.stats.units.pictures",
                s.image_pictures,
                &[],
            ));
        }
        if s.image_words > 0 {
            parts.push(i18n::tf(
                "history.stats.feature.words_compact",
                &[("count", &compact(s.image_words))],
            ));
        }
        if s.image_tables > 0 {
            parts.push(i18n::tp("history.stats.units.tables", s.image_tables, &[]));
        }
        join_parts(&parts, i18n::t("history.stats.feature.images_fallback"))
    };

    let screenshot_detail = if s.screenshots == 0 {
        not_used()
    } else {
        let mut parts = Vec::new();
        if s.screenshot_areas > 0 {
            parts.push(i18n::tf(
                "history.stats.feature.area",
                &[("count", &group_digits(s.screenshot_areas))],
            ));
        }
        if s.screenshot_full > 0 {
            parts.push(i18n::tf(
                "history.stats.feature.full",
                &[("count", &group_digits(s.screenshot_full))],
            ));
        }
        if s.screenshots_saved > 0 {
            parts.push(i18n::tf(
                "history.stats.feature.saved",
                &[("count", &group_digits(s.screenshots_saved))],
            ));
        }
        join_parts(
            &parts,
            i18n::t("history.stats.feature.screenshots_fallback"),
        )
    };

    let read_total = s.readings + s.audio_saved;
    let read_detail = if read_total == 0 {
        not_used()
    } else {
        let mut parts = Vec::new();
        if s.read_words > 0 {
            parts.push(i18n::tf(
                "history.stats.feature.words_compact",
                &[("count", &compact(s.read_words))],
            ));
        }
        if s.read_ms > 0 {
            parts.push(i18n::tf(
                "history.stats.feature.played",
                &[("count", &format_span(s.read_ms))],
            ));
        }
        if s.audio_saved > 0 {
            parts.push(i18n::tf(
                "history.stats.feature.saved",
                &[("count", &group_digits(s.audio_saved))],
            ));
        }
        join_parts(&parts, i18n::t("history.stats.feature.read_aloud_fallback"))
    };

    let transcribe_detail = if s.transcriptions == 0 {
        not_used()
    } else {
        let mut parts = Vec::new();
        if s.transcription_words > 0 {
            parts.push(i18n::tf(
                "history.stats.feature.words_compact",
                &[("count", &compact(s.transcription_words))],
            ));
        }
        join_parts(&parts, i18n::t("history.stats.feature.transcribe_fallback"))
    };

    let mut rows = [
        FeatureRow {
            label: i18n::t("history.kinds.launcher"),
            tint: Tint::Blue,
            count: s.launcher_runs,
            detail: launcher_detail,
        },
        FeatureRow {
            label: i18n::t("history.kinds.voice_command"),
            tint: Tint::Green,
            count: s.voice_commands,
            detail: voice_cmd_detail,
        },
        FeatureRow {
            label: i18n::t("history.kinds.dictation"),
            tint: Tint::Blue,
            count: s.dictations,
            detail: dictation_detail,
        },
        FeatureRow {
            label: i18n::t("history.kinds.translate"),
            tint: Tint::Purple,
            count: s.translations,
            detail: translate_detail,
        },
        FeatureRow {
            label: i18n::t("history.kinds.ask"),
            tint: Tint::Green,
            count: s.questions,
            detail: ask_detail,
        },
        FeatureRow {
            label: i18n::t("history.kinds.polish"),
            tint: Tint::Rose,
            count: s.polishes,
            detail: polish_detail,
        },
        FeatureRow {
            label: i18n::t("history.kinds.inbox"),
            tint: Tint::Amber,
            count: s.inbox_notes,
            detail: inbox_detail,
        },
        FeatureRow {
            label: i18n::t("history.stats.sections.images"),
            tint: Tint::Amber,
            count: s.images,
            detail: image_detail,
        },
        FeatureRow {
            label: i18n::t("history.stats.sections.screenshots"),
            tint: Tint::Teal,
            count: s.screenshots,
            detail: screenshot_detail,
        },
        FeatureRow {
            label: i18n::t("history.stats.sections.read_aloud"),
            tint: Tint::Blue,
            count: read_total,
            detail: read_detail,
        },
        FeatureRow {
            label: i18n::t("history.kinds.transcribe"),
            tint: Tint::Teal,
            count: s.transcriptions,
            detail: transcribe_detail,
        },
    ];
    rows.sort_by_key(|row| std::cmp::Reverse(row.count));
    rows
}

fn launcher_facts(s: &Stats) -> Vec<Fact> {
    if s.launcher_runs == 0 && s.voice_commands == 0 && s.launcher_ai_asks == 0 {
        return Vec::new();
    }
    let mut facts = Vec::new();
    let mut apps_parts = Vec::new();
    if s.launcher_apps_launched > 0 {
        apps_parts.push(i18n::tf(
            "history.stats.launcher.launched",
            &[("count", &group_digits(s.launcher_apps_launched))],
        ));
    }
    if s.launcher_apps_switched > 0 {
        apps_parts.push(i18n::tf(
            "history.stats.launcher.switched",
            &[("count", &group_digits(s.launcher_apps_switched))],
        ));
    }
    if s.launcher_apps_closed > 0 {
        apps_parts.push(i18n::tf(
            "history.stats.feature.closed",
            &[("count", &group_digits(s.launcher_apps_closed))],
        ));
    }
    if !apps_parts.is_empty() {
        facts.push((
            i18n::t("history.stats.launcher.apps_controlled"),
            apps_parts.join(" \u{b7} "),
        ));
    }
    let mut sys_parts = Vec::new();
    if s.launcher_volume_changes > 0 {
        sys_parts.push(i18n::tp(
            "history.stats.units.volume_tweaks",
            s.launcher_volume_changes,
            &[],
        ));
    }
    if s.launcher_system_actions > 0 {
        sys_parts.push(i18n::tp(
            "history.stats.units.system_actions",
            s.launcher_system_actions,
            &[],
        ));
    }
    if !sys_parts.is_empty() {
        facts.push((
            i18n::t("history.stats.launcher.system_controls"),
            sys_parts.join(" \u{b7} "),
        ));
    }
    let top_apps = stats::top_entries(&s.launcher_apps, 3);
    match top_apps.as_slice() {
        [] => {}
        [(name, count)] => {
            let detail = i18n::tp("history.stats.units.times", *count, &[]);
            facts.push((
                i18n::t("history.stats.launcher.most_launched_app"),
                i18n::tf(
                    "history.stats.name_with_detail",
                    &[("name", name), ("detail", &detail)],
                ),
            ));
        }
        many => {
            let list = many
                .iter()
                .map(|(name, count)| {
                    i18n::tf(
                        "history.stats.name_with_detail",
                        &[("name", name), ("detail", &group_digits(*count))],
                    )
                })
                .collect::<Vec<_>>()
                .join(" \u{b7} ");
            facts.push((i18n::t("history.stats.launcher.most_launched_apps"), list));
        }
    }
    if let Some(local_pct) = s.local_voice_command_pct() {
        let local = i18n::format_number(local_pct);
        let value = if s.voice_commands_llm == 0 {
            i18n::tf(
                "history.stats.launcher.routing_all_local",
                &[("pct", &local)],
            )
        } else {
            let llm = i18n::format_number(100u64.saturating_sub(local_pct));
            i18n::tf(
                "history.stats.launcher.routing_split",
                &[("local", &local), ("llm", &llm)],
            )
        };
        facts.push((i18n::t("history.stats.launcher.voice_routing"), value));
    }
    if s.voice_commands_confirmed > 0 {
        facts.push((
            i18n::t("history.stats.launcher.confirmed_safely"),
            i18n::tp(
                "history.stats.units.guarded_commands",
                s.voice_commands_confirmed,
                &[],
            ),
        ));
    }
    if s.launcher_ai_asks > 0 {
        facts.push((
            i18n::t("history.stats.launcher.quick_ai"),
            i18n::tp("history.stats.units.questions", s.launcher_ai_asks, &[]),
        ));
    }
    facts
}

/// What a 3.5-inch "1.44 MB" floppy disk holds.
const FLOPPY_BYTES: u64 = 1_474_560;

fn fun_facts(s: &Stats) -> Vec<Fact> {
    let mut facts = Vec::new();
    if s.jobs() >= 5 {
        let style = if let Some(speedup) = s.typing_speedup().filter(|&x| x >= 3.0) {
            let speedup = i18n::format_decimal(speedup, 1);
            i18n::tf(
                "history.stats.fun.style_fast_talker",
                &[("speedup", &speedup)],
            )
        } else if (s.launcher_runs + s.voice_commands) * 2 >= s.jobs() {
            i18n::t("history.stats.fun.style_commander").into()
        } else if s.languages.len() >= 2 {
            let languages = i18n::tp(
                "history.stats.units.languages",
                s.languages.len() as u64,
                &[],
            );
            i18n::tf(
                "history.stats.fun.style_polyglot",
                &[("languages", &languages)],
            )
        } else if s.active_features() >= 6 {
            let used = i18n::format_number(s.active_features());
            i18n::tf("history.stats.fun.style_all_rounder", &[("used", &used)])
        } else if s.dictations > 0 {
            i18n::t("history.stats.fun.style_hands_free").into()
        } else {
            i18n::t("history.stats.fun.style_groove").into()
        };
        facts.push((i18n::t("history.stats.fun.your_style"), style));
    }
    if s.words_written >= 250 {
        let pages = i18n::tp("history.stats.units.pages", s.words_written / 250, &[]);
        let value = if s.words_written >= 50_000 {
            let novels = i18n::format_decimal(s.words_written as f64 / 50_000.0, 1);
            i18n::tf(
                "history.stats.fun.equiv_novels",
                &[("novels", &novels), ("pages", &pages)],
            )
        } else {
            i18n::tf("history.stats.fun.equiv_pages", &[("pages", &pages)])
        };
        facts.push((i18n::t("history.stats.fun.writing_equivalent"), value));
    }
    if s.characters_written >= 200 {
        facts.push((
            i18n::t("history.stats.fun.keystrokes_spared"),
            i18n::tf(
                "history.stats.fun.keystrokes",
                &[("count", &compact(s.characters_written))],
            ),
        ));
    }
    let menu_skips = s.launcher_apps_launched
        + s.launcher_apps_switched
        + s.launcher_apps_closed
        + s.launcher_volume_changes
        + s.launcher_system_actions;
    if menu_skips > 0 {
        facts.push((
            i18n::t("history.stats.fun.menu_hunts_skipped"),
            i18n::tp("history.stats.units.clicks", menu_skips, &[]),
        ));
    }
    if s.voice_commands > 0 && s.launcher_runs > 0 {
        let total = s.voice_commands + s.launcher_runs;
        let voice_pct = (s.voice_commands * 100 + total / 2) / total;
        let voice = i18n::format_number(voice_pct);
        let keyboard = i18n::format_number(100u64.saturating_sub(voice_pct));
        facts.push((
            i18n::t("history.stats.fun.command_split"),
            i18n::tf(
                "history.stats.fun.command_split_value",
                &[("voice", &voice), ("keyboard", &keyboard)],
            ),
        ));
    }
    let coffee_breaks = s.time_saved_ms() / (15 * 60_000);
    if coffee_breaks > 0 {
        let breaks = i18n::tp("history.stats.units.breaks", coffee_breaks, &[]);
        facts.push((
            i18n::t("history.stats.fun.coffee_breaks_earned"),
            i18n::tf(
                "history.stats.fun.coffee_breaks_value",
                &[("breaks", &breaks)],
            ),
        ));
    }
    if s.uploaded_bytes > 0 {
        let size = audio_file::format_size(s.uploaded_bytes);
        let floppies = s.uploaded_bytes / FLOPPY_BYTES;
        let value = if floppies > 0 {
            let floppies = i18n::tp("history.stats.units.floppies", floppies, &[]);
            i18n::tf(
                "history.stats.fun.recordings_sent_value",
                &[("size", &size), ("floppies", &floppies)],
            )
        } else {
            size
        };
        facts.push((i18n::t("history.stats.fun.recordings_sent"), value));
    }
    if s.shortcuts_opened > 0 {
        facts.push((
            i18n::t("history.stats.fun.cheat_sheet_peeks"),
            i18n::tp("history.stats.units.times", s.shortcuts_opened, &[]),
        ));
    }
    facts
}

fn inbox_facts(s: &Stats) -> Vec<Fact> {
    if s.inbox_notes == 0 {
        return Vec::new();
    }
    let mut facts = vec![(
        i18n::t("history.stats.inbox.notes_captured"),
        group_digits(s.inbox_notes),
    )];
    let typed = s.inbox_notes.saturating_sub(s.inbox_voice_notes);
    let mut sources = Vec::new();
    if s.inbox_voice_notes > 0 {
        sources.push(i18n::tf(
            "history.stats.feature.by_voice",
            &[("count", &group_digits(s.inbox_voice_notes))],
        ));
    }
    if typed > 0 {
        sources.push(i18n::tf(
            "history.stats.inbox.typed",
            &[("count", &group_digits(typed))],
        ));
    }
    if !sources.is_empty() {
        facts.push((
            i18n::t("history.stats.inbox.capture_source"),
            sources.join(" \u{b7} "),
        ));
    }
    if s.inbox_words > 0 {
        facts.push((
            i18n::t("history.stats.inbox.words_saved"),
            group_digits(s.inbox_words),
        ));
    }
    if s.inbox_archived > 0 {
        facts.push((
            i18n::t("history.stats.inbox.triaged_to_done"),
            i18n::tp("history.stats.units.notes", s.inbox_archived, &[]),
        ));
    }
    facts
}

fn screenshot_facts(s: &Stats) -> Vec<Fact> {
    if s.screenshots == 0 {
        return Vec::new();
    }
    let mut facts = vec![(
        i18n::t("history.stats.screenshots.taken"),
        group_digits(s.screenshots),
    )];
    let mut modes = Vec::new();
    if s.screenshot_areas > 0 {
        modes.push(i18n::tf(
            "history.stats.feature.area",
            &[("count", &group_digits(s.screenshot_areas))],
        ));
    }
    if s.screenshot_full > 0 {
        modes.push(i18n::tf(
            "history.stats.screenshots.full_screen",
            &[("count", &group_digits(s.screenshot_full))],
        ));
    }
    if !modes.is_empty() {
        facts.push((
            i18n::t("history.stats.screenshots.capture_mode"),
            modes.join(" \u{b7} "),
        ));
    }
    if s.screenshots_saved > 0 {
        facts.push((
            i18n::t("history.stats.screenshots.saved_to_disk"),
            i18n::tp("history.stats.units.files", s.screenshots_saved, &[]),
        ));
    }
    facts
}

fn image_facts(s: &Stats) -> Vec<Fact> {
    if s.images == 0 {
        return Vec::new();
    }
    let mut facts = Vec::new();
    if s.image_pictures > 0 {
        let value = if s.images > s.image_pictures {
            let count = group_digits(s.image_pictures);
            let requests = i18n::tp("history.stats.units.requests", s.images, &[]);
            i18n::tf(
                "history.stats.images.pictures_with_requests",
                &[("count", &count), ("requests", &requests)],
            )
        } else {
            group_digits(s.image_pictures)
        };
        facts.push((i18n::t("history.stats.images.pictures"), value));
    } else {
        facts.push((
            i18n::t("history.stats.images.requests"),
            group_digits(s.images),
        ));
    }
    let mut kinds = Vec::new();
    for (count, key) in [
        (s.image_texts, "history.stats.units.texts"),
        (s.image_tables, "history.stats.units.tables"),
        (s.image_descriptions, "history.stats.units.descriptions"),
        (s.image_answers, "history.stats.units.answers"),
    ] {
        if count > 0 {
            kinds.push(i18n::tp(key, count, &[]));
        }
    }
    if !kinds.is_empty() {
        facts.push((
            i18n::t("history.stats.images.results"),
            kinds.join(" \u{b7} "),
        ));
    }
    if s.image_words > 0 {
        facts.push((
            i18n::t("history.stats.images.words_read"),
            group_digits(s.image_words),
        ));
    }
    if s.image_spoken > 0 {
        facts.push((
            i18n::t("history.stats.images.asked_by_voice"),
            i18n::tp("history.stats.units.questions", s.image_spoken, &[]),
        ));
    }
    if s.image_auto_copied > 0 {
        facts.push((
            i18n::t("history.stats.images.copied_automatically"),
            i18n::tp("history.stats.units.times", s.image_auto_copied, &[]),
        ));
    }
    if let Some(avg) = s.image_llm_avg_ms() {
        facts.push((
            i18n::t("history.stats.images.avg_model_time"),
            format_duration(avg, 2),
        ));
    }
    if s.image_input_tokens + s.image_output_tokens > 0 {
        facts.push((
            i18n::t("history.stats.images.tokens"),
            i18n::tf(
                "history.stats.tokens_in_out",
                &[
                    ("input", &compact(s.image_input_tokens)),
                    ("output", &compact(s.image_output_tokens)),
                ],
            ),
        ));
    }
    facts
}

fn read_aloud_facts(s: &Stats) -> Vec<Fact> {
    if s.readings == 0 && s.audio_saved == 0 {
        return Vec::new();
    }
    let mut facts = Vec::new();
    if s.readings > 0 {
        facts.push((
            i18n::t("history.stats.read_aloud.texts_read"),
            group_digits(s.readings),
        ));
    }
    if s.read_ms > 0 {
        let span = format_span(s.read_ms);
        let value = match Stats::average_ms(s.read_ms, s.readings) {
            Some(avg) if s.readings > 1 => {
                let avg = format_duration(avg, 0);
                i18n::tf(
                    "history.stats.read_aloud.time_with_avg",
                    &[("span", &span), ("avg", &avg)],
                )
            }
            _ => span,
        };
        facts.push((i18n::t("history.stats.read_aloud.time_listened"), value));
    }
    if s.read_words > 0 {
        facts.push((
            i18n::t("history.stats.read_aloud.words_read"),
            group_digits(s.read_words),
        ));
    }
    if let Some(wpm) = s.reading_wpm() {
        facts.push((
            i18n::t("history.stats.read_aloud.listening_pace"),
            i18n::tf(
                "history.stats.wpm_label",
                &[("wpm", &i18n::format_number(wpm))],
            ),
        ));
    }
    if s.audio_saved > 0 {
        let files = i18n::tp("history.stats.units.files", s.audio_saved, &[]);
        let value = if s.audio_saved_ms > 0 {
            let span = format_span(s.audio_saved_ms);
            i18n::tf(
                "history.stats.read_aloud.files_with_span",
                &[("files", &files), ("span", &span)],
            )
        } else {
            files
        };
        facts.push((i18n::t("history.stats.read_aloud.audio_files_saved"), value));
    }
    facts
}

fn speed_facts(s: &Stats) -> Vec<Fact> {
    let mut facts = Vec::new();
    if let Some(wpm) = s.speaking_wpm() {
        let wpm = i18n::format_number(wpm);
        let value = match s.typing_speedup() {
            Some(speedup) => {
                let speedup = i18n::format_decimal(speedup, 1);
                i18n::tf(
                    "history.stats.speed.pace_with_speedup",
                    &[("wpm", &wpm), ("speedup", &speedup)],
                )
            }
            None => i18n::tf("history.stats.wpm_label", &[("wpm", &wpm)]),
        };
        facts.push((i18n::t("history.stats.speed.speaking_pace"), value));
    }
    if let Some(speed) = s.transcription_speed() {
        let speed = i18n::format_decimal(speed, 0);
        let value = match Stats::average_ms(s.transcribe_ms, s.recorded_jobs()) {
            Some(avg) => {
                let avg = format_duration(avg, 2);
                i18n::tf(
                    "history.stats.speed.transcription_with_avg",
                    &[("speed", &speed), ("avg", &avg)],
                )
            }
            None => i18n::tf(
                "history.stats.speed.transcription_only",
                &[("speed", &speed)],
            ),
        };
        facts.push((i18n::t("history.stats.speed.transcription_speed"), value));
    }
    if let Some(avg) = s.text_llm_avg_ms() {
        let label = if s.image_llm_avg_ms().is_some() {
            i18n::t("history.stats.speed.avg_llm_time_text")
        } else {
            i18n::t("history.stats.speed.avg_llm_time")
        };
        facts.push((label, format_duration(avg, 2)));
    }
    if s.fastest_ms > 0 {
        facts.push((
            i18n::t("history.stats.speed.fastest_turnaround"),
            format_duration(s.fastest_ms, 2),
        ));
    }
    facts
}

fn word_facts(s: &Stats) -> Vec<Fact> {
    let mut facts = Vec::new();
    if s.words_spoken > 0 {
        let count = group_digits(s.words_spoken);
        let value = match s.avg_words_per_recording() {
            Some(avg) if s.recorded_jobs() > 1 => i18n::tf(
                "history.stats.words.spoken_with_avg",
                &[("count", &count), ("avg", &group_digits(avg))],
            ),
            _ => count,
        };
        facts.push((i18n::t("history.stats.words.spoken"), value));
    }
    if s.words_tidied > 0 {
        facts.push((
            i18n::t("history.stats.words.tidied"),
            i18n::tp("history.stats.units.words", s.words_tidied, &[]),
        ));
    }
    if s.answer_words > 0 {
        facts.push((
            i18n::t("history.stats.words.in_answers"),
            group_digits(s.answer_words),
        ));
    }
    if s.input_tokens + s.output_tokens > 0 {
        facts.push((
            i18n::t("history.stats.words.total_tokens"),
            i18n::tf(
                "history.stats.tokens_in_out",
                &[
                    ("input", &compact(s.input_tokens)),
                    ("output", &compact(s.output_tokens)),
                ],
            ),
        ));
    }
    facts
}

fn favorite_facts(s: &Stats) -> Vec<Fact> {
    let mut facts = Vec::new();
    let languages = stats::top_entries(&s.languages, 3);
    match languages.as_slice() {
        [] => {}
        [(name, count)] => {
            let localized = languages::display_name_for_english_name(name);
            let detail = i18n::tp("history.stats.units.times", *count, &[]);
            facts.push((
                i18n::t("history.stats.favorites.top_language"),
                i18n::tf(
                    "history.stats.name_with_detail",
                    &[("name", &localized), ("detail", &detail)],
                ),
            ));
        }
        many => {
            let list = many
                .iter()
                .map(|(name, count)| {
                    let localized = languages::display_name_for_english_name(name);
                    i18n::tf(
                        "history.stats.name_with_detail",
                        &[("name", &localized), ("detail", &group_digits(*count))],
                    )
                })
                .collect::<Vec<_>>()
                .join(" \u{b7} ");
            facts.push((i18n::t("history.stats.favorites.languages"), list));
        }
    }
    let mut add = |label, map| {
        if let Some((name, count)) = stats::favorite(map) {
            let detail = i18n::tp("history.stats.units.times", count, &[]);
            facts.push((
                label,
                i18n::tf(
                    "history.stats.name_with_detail",
                    &[("name", name), ("detail", &detail)],
                ),
            ));
        }
    };
    add(
        i18n::t("history.stats.favorites.speech_model"),
        &s.stt_models,
    );
    add(
        i18n::t("history.stats.favorites.language_model"),
        &s.llm_models,
    );
    add(
        i18n::t("history.stats.favorites.voice_model"),
        &s.tts_models,
    );
    facts
}

fn tiles(ui: &mut Ui, tiles: &[Tile]) {
    let dark = theme::is_dark(ui);
    for pair in tiles.chunks(2) {
        ui.columns(pair.len(), |columns| {
            for (ui, tile) in columns.iter_mut().zip(pair) {
                egui::Frame::new()
                    .fill(theme::card_fill(dark))
                    .stroke(Stroke::new(1.0, theme::card_border(dark)))
                    .corner_radius(theme::CARD_RADIUS)
                    .inner_margin(egui::Margin::symmetric(16, 14))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.spacing_mut().item_spacing.y = 2.0;
                        ui.label(RichText::new(tile.label).color(theme::muted(ui)));
                        ui.label(
                            RichText::new(&tile.value)
                                .size(26.0)
                                .strong()
                                .color(theme::accent(dark)),
                        );
                        ui.add(
                            egui::Label::new(
                                RichText::new(&tile.detail).small().color(theme::muted(ui)),
                            )
                            .truncate(),
                        );
                    });
            }
        });
        ui.add_space(10.0);
    }
}

/// Static proportional bar + one row per feature, so every capability is shown
/// without truncation.
fn feature_breakdown(ui: &mut Ui, items: &[FeatureRow], total: u64) {
    let dark = theme::is_dark(ui);
    let muted_dot = theme::muted(ui).gamma_multiply(0.45);
    widgets::group(
        ui,
        Some(i18n::t("history.stats.sections.by_feature")),
        |rows| {
            rows.block(|ui| {
                proportion_bar(ui, items, total, dark);
            });
            for item in items {
                let color = if item.count > 0 {
                    theme::tint(item.tint, dark)
                } else {
                    muted_dot
                };
                let share = format_share(item.count, total);
                rows.row_with(
                    true,
                    |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 10.0;
                            widgets::status_dot(ui, color);
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 1.0;
                                let name = RichText::new(item.label);
                                ui.label(if item.count > 0 {
                                    name
                                } else {
                                    name.color(theme::muted(ui))
                                });
                                ui.label(
                                    RichText::new(&item.detail).small().color(theme::muted(ui)),
                                );
                            });
                        });
                    },
                    |ui| {
                        if item.count > 0 {
                            ui.label(RichText::new(&share).small().color(theme::muted(ui)));
                            ui.add_space(6.0);
                            ui.label(RichText::new(group_digits(item.count)).strong());
                        } else {
                            ui.label(RichText::new("0").color(theme::muted(ui)));
                        }
                    },
                );
            }
        },
    );
}

fn proportion_bar(ui: &mut Ui, items: &[FeatureRow], total: u64, dark: bool) {
    const HEIGHT: f32 = 8.0;
    const GAP: f32 = 2.0;
    const MIN_SEG: f32 = 4.0;
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, HEIGHT), Sense::hover());
    let painter = ui.painter();
    let radius = CornerRadius::same((HEIGHT / 2.0) as u8);
    painter.rect_filled(rect, radius, theme::card_border(dark).gamma_multiply(0.6));
    let active: Vec<&FeatureRow> = items.iter().filter(|i| i.count > 0).collect();
    if active.is_empty() || total == 0 {
        return;
    }
    let gaps = GAP * (active.len().saturating_sub(1) as f32);
    let usable = (width - gaps).max(0.0);
    // Reserve a tiny floor for very small slices, then split the rest proportionally.
    let raw: Vec<f32> = active
        .iter()
        .map(|item| (usable * (item.count as f32 / total as f32)).max(MIN_SEG))
        .collect();
    let sum: f32 = raw.iter().sum();
    let scale = if sum > usable && sum > 0.0 {
        usable / sum
    } else {
        1.0
    };
    let mut x = rect.left();
    for (idx, (item, w)) in active.iter().zip(raw).enumerate() {
        let seg_w = w * scale;
        let right = if idx + 1 == active.len() {
            rect.right()
        } else {
            (x + seg_w).min(rect.right())
        };
        let seg =
            egui::Rect::from_min_max(egui::pos2(x, rect.top()), egui::pos2(right, rect.bottom()));
        let r = CornerRadius {
            nw: if idx == 0 { (HEIGHT / 2.0) as u8 } else { 0 },
            sw: if idx == 0 { (HEIGHT / 2.0) as u8 } else { 0 },
            ne: if idx + 1 == active.len() {
                (HEIGHT / 2.0) as u8
            } else {
                0
            },
            se: if idx + 1 == active.len() {
                (HEIGHT / 2.0) as u8
            } else {
                0
            },
        };
        painter.rect_filled(seg, r, theme::tint(item.tint, dark));
        x = right + GAP;
    }
    let summary = active
        .iter()
        .map(|i| {
            i18n::tf(
                "history.stats.bar_tooltip",
                &[
                    ("label", i.label),
                    ("count", &group_digits(i.count)),
                    ("share", &format_share(i.count, total)),
                ],
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    response.on_hover_text(summary);
}

fn facts(ui: &mut Ui, title: &str, facts: &[Fact]) {
    if facts.is_empty() {
        return;
    }
    widgets::group(ui, Some(title), |rows| {
        for (label, value) in facts {
            rows.row(label, None, |ui| {
                ui.label(RichText::new(value).strong());
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn numbers_read_well() {
        assert_eq!(group_digits(0), "0");
        assert_eq!(group_digits(999), "999");
        assert_eq!(group_digits(1_234_567), "1,234,567");
        assert_eq!(compact(9_999), "9,999");
        assert_eq!(compact(12_345), "12.3k");
        assert_eq!(compact(4_100_000), "4.1M");
        assert_eq!(format_span(45_000), "45 s");
        assert_eq!(format_span(12 * 60_000 + 30_000), "12 min");
        assert_eq!(format_span(2 * 3_600_000 + 5 * 60_000), "2 h 05 min");
        assert_eq!(plural(1, "word", "words"), "1 word");
        assert_eq!(plural(1200, "word", "words"), "1,200 words");
        assert_eq!(format_share(0, 100), "");
        assert_eq!(format_share(1, 500), "<1%");
        assert_eq!(format_share(25, 100), "25%");
        assert_eq!(daily_rate(120, 10), "12/day");
        assert_eq!(daily_rate(25, 10), "2.5/day");
        assert_eq!(counting_for(1_000, 1_000), "Counting since today");
        assert_eq!(counting_for(86_400 + 5, 5), "Counting for 1 day");
        assert_eq!(counting_for(23 * 86_400, 0), "Counting for 23 days");
    }

    #[test]
    fn feature_breakdown_lists_all_features_most_used_first() {
        let stats = Stats {
            launcher_runs: 10,
            dictations: 769,
            questions: 10,
            images: 4,
            image_pictures: 3,
            image_words: 600,
            image_tables: 2,
            screenshots: 462,
            ..Stats::default()
        };
        let rows = feature_rows(&stats);
        let labels: Vec<&str> = rows.iter().map(|r| r.label).collect();
        assert_eq!(
            labels,
            [
                "Dictation",
                "Screenshots",
                "Launcher",
                "Ask",
                "Images",
                "Voice command",
                "Translate",
                "Polish",
                "Voice Inbox",
                "Read aloud",
                "Transcribe",
            ]
        );
        assert_eq!(rows[4].count, 4);
        assert_eq!(rows[4].detail, "3 pictures · 600 words · 2 tables");
        assert_eq!(rows[5].detail, "Not used yet");
    }

    #[test]
    fn launcher_and_fun_sections_highlight_apps_routing_and_milestones() {
        let empty = Stats::default();
        assert!(launcher_facts(&empty).is_empty());
        assert!(fun_facts(&empty).is_empty());

        let stats = Stats {
            launcher_runs: 10,
            launcher_apps_launched: 8,
            launcher_apps_switched: 4,
            launcher_apps_closed: 2,
            launcher_volume_changes: 5,
            launcher_system_actions: 1,
            launcher_ai_asks: 3,
            voice_commands: 10,
            voice_commands_local: 8,
            voice_commands_llm: 2,
            voice_commands_confirmed: 1,
            shortcuts_opened: 4,
            uploaded_bytes: 4_400_000,
            words_written: 1_500,
            characters_written: 9_000,
            launcher_apps: BTreeMap::from([
                ("Firefox".to_string(), 9),
                ("Terminal".to_string(), 3),
            ]),
            ..Stats::default()
        };
        let launcher = launcher_facts(&stats);
        assert!(launcher.contains(&(
            "Apps controlled",
            "8 launched · 4 switched · 2 closed".into()
        )));
        assert!(launcher.contains(&(
            "System controls",
            "5 volume tweaks · 1 system action".into()
        )));
        assert!(launcher.contains(&("Most launched apps", "Firefox (9) · Terminal (3)".into())));
        assert!(launcher.contains(&(
            "Voice command routing",
            "80% instant local · 20% AI-routed".into()
        )));
        assert!(launcher.contains(&("Confirmed safely", "1 guarded command".into())));
        assert!(launcher.contains(&("Quick AI from Launcher", "3 questions".into())));

        let fun = fun_facts(&stats);
        assert!(fun.contains(&("Your style", "Keyboard and voice commander".into())));
        assert!(fun.contains(&("Writing equivalent", "About 6 pages of a book".into())));
        assert!(fun.contains(&("Keystrokes spared", "9,000 keystrokes".into())));
        assert!(fun.contains(&("Menu hunts skipped", "20 clicks".into())));
        assert!(fun.contains(&("Command split", "50% by voice · 50% by keyboard".into())));
        assert!(fun.contains(&("Cheat sheet peeks", "4 times".into())));
        assert!(fun.contains(&("Recordings sent", "4.2 MB, about 2 floppy disks".into())));
        let small = fun_facts(&Stats {
            uploaded_bytes: 64_044,
            ..Stats::default()
        });
        assert_eq!(small, [("Recordings sent", "63 KB".into())]);
    }

    #[test]
    fn image_section_shows_pictures_results_timing_and_tokens() {
        let empty = Stats::default();
        assert!(image_facts(&empty).is_empty());

        let stats = Stats {
            images: 28,
            image_pictures: 18,
            image_texts: 12,
            image_tables: 5,
            image_descriptions: 4,
            image_answers: 7,
            image_spoken: 6,
            image_auto_copied: 15,
            image_words: 3_420,
            image_ms: 67_200,
            image_llm_jobs: 28,
            image_input_tokens: 420_000,
            image_output_tokens: 14_200,
            ..Stats::default()
        };
        let facts = image_facts(&stats);
        assert!(facts.contains(&("Pictures", "18 (28 requests)".into())));
        assert!(facts.contains(&(
            "Results",
            "12 texts \u{b7} 5 tables \u{b7} 4 descriptions \u{b7} 7 answers".into()
        )));
        assert!(facts.contains(&("Words read from images", "3,420".into())));
        assert!(facts.contains(&("Asked by voice", "6 questions".into())));
        assert!(facts.contains(&("Copied automatically", "15 times".into())));
        assert!(facts.contains(&("Average image model time", "2.40 s".into())));
        assert!(facts.contains(&("Image tokens", "420.0k in \u{b7} 14.2k out".into())));
    }

    #[test]
    fn read_aloud_section_shows_listening_pace_and_saved_audio() {
        let empty = Stats::default();
        assert!(read_aloud_facts(&empty).is_empty());

        let stats = Stats {
            readings: 2,
            read_words: 300,
            read_ms: 120_000,
            audio_saved: 3,
            audio_saved_ms: 240_000,
            tts_models: BTreeMap::from([("voice".to_string(), 5)]),
            ..Stats::default()
        };
        let facts = read_aloud_facts(&stats);
        assert!(facts.contains(&("Texts read aloud", "2".into())));
        assert!(facts.contains(&("Time listened", "2 min (avg 1:00)".into())));
        assert!(facts.contains(&("Words read aloud", "300".into())));
        assert!(facts.contains(&("Listening pace", "150 words a minute".into())));
        assert!(facts.contains(&("Audio files saved", "3 files (4 min)".into())));
        assert!(favorite_facts(&stats).contains(&("Voice model", "voice (5 times)".into())));
    }

    #[test]
    fn hero_tiles_stay_concise_and_never_list_every_job_kind() {
        let stats = Stats {
            since: 1_000,
            dictations: 100,
            translations: 20,
            questions: 10,
            images: 15,
            readings: 5,
            audio_ms: 60_000,
            longest_recording_ms: 12_000,
            words_spoken: 160,
            words_written: 160,
            characters_written: 900,
            ..Stats::default()
        };
        let tiles = hero_tiles(&stats, 1_000 + 10 * 86_400);
        assert_eq!(tiles[1].detail, "4.0\u{d7} typing speed (40 wpm)");
        assert_eq!(tiles[3].value, "150");
        assert_eq!(tiles[3].detail, "15/day \u{b7} 5 of 11 features");
    }

    #[test]
    fn facts_appear_only_when_there_is_something_to_say() {
        let empty = Stats::default();
        assert!(speed_facts(&empty).is_empty());
        assert!(word_facts(&empty).is_empty());
        assert!(favorite_facts(&empty).is_empty());

        let stats = Stats {
            dictations: 2,
            voice_jobs: 2,
            audio_ms: 60_000,
            transcribe_ms: 2_000,
            llm_ms: 1_000,
            llm_jobs: 2,
            fastest_ms: 800,
            words_spoken: 150,
            words_tidied: 3,
            input_tokens: 12_000,
            output_tokens: 400,
            languages: BTreeMap::from([("German".to_string(), 3), ("Spanish".to_string(), 1)]),
            llm_models: BTreeMap::from([("qwen".to_string(), 2)]),
            ..Stats::default()
        };
        let speed = speed_facts(&stats);
        assert!(speed.contains(&(
            "Your speaking pace",
            "150 words a minute (3.8\u{d7} typing)".into()
        )));
        assert!(speed.contains(&(
            "Transcription speed",
            "30\u{d7} real time \u{b7} avg 1.00 s".into()
        )));
        assert!(speed.contains(&("Average language model time", "0.50 s".into())));
        let words = word_facts(&stats);
        assert!(words.contains(&("Words spoken", "150 (avg 75/recording)".into())));
        assert!(words.contains(&("Fillers and stutters tidied away", "3 words".into())));
        assert!(words.contains(&("Total tokens", "12.0k in \u{b7} 400 out".into())));
        let favorites = favorite_facts(&stats);
        assert!(favorites.contains(&(
            "Translation languages",
            "German (3) \u{b7} Spanish (1)".into()
        )));
        assert!(favorites.contains(&("Language model", "qwen (2 times)".into())));
    }

    #[test]
    fn text_and_image_llm_averages_stay_separate() {
        let stats = Stats {
            dictations: 2,
            images: 2,
            llm_ms: 6_000,
            llm_jobs: 4,
            image_ms: 5_000,
            image_llm_jobs: 2,
            ..Stats::default()
        };
        assert!(
            speed_facts(&stats).contains(&("Average language model time (text)", "0.50 s".into()))
        );
        assert!(image_facts(&stats).contains(&("Average image model time", "2.50 s".into())));
    }
}
