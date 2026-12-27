#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod usn;

use std::os::windows::process::CommandExt;
use std::process::Command;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::Duration as StdDuration;

use chrono::{DateTime, Datelike, Duration as ChronoDuration, Local, NaiveDate, NaiveDateTime, TimeZone, Utc};
use eframe::egui::{
    self, pos2, vec2, Align, Align2, CentralPanel, Color32, CornerRadius, CursorIcon, FontId, Frame,
    Layout, Margin, Rect, Response, RichText, ScrollArea, Sense, Stroke, StrokeKind, TextEdit, Ui,
};
use usn::{ChangeKind, DriveInfo, FileChange, FolderSummary, ScanResult};

const BG: Color32 = Color32::from_rgb(8, 13, 21);
const CARD: Color32 = Color32::from_rgb(15, 24, 38);
const CARD_HOVER: Color32 = Color32::from_rgb(22, 35, 53);
const CARD_SELECTED: Color32 = Color32::from_rgb(13, 39, 48);
const BORDER: Color32 = Color32::from_rgb(31, 46, 66);
const TEXT: Color32 = Color32::from_rgb(232, 239, 247);
const MUTED: Color32 = Color32::from_rgb(139, 155, 176);
const FAINT: Color32 = Color32::from_rgb(95, 112, 134);
const ACCENT: Color32 = Color32::from_rgb(45, 212, 191);
const ACCENT_DIM: Color32 = Color32::from_rgb(15, 58, 60);
const ON_ACCENT: Color32 = Color32::from_rgb(5, 25, 28);
const BLUE: Color32 = Color32::from_rgb(56, 189, 248);
const PURPLE: Color32 = Color32::from_rgb(167, 139, 250);
const AMBER: Color32 = Color32::from_rgb(251, 191, 36);
const AMBER_BG: Color32 = Color32::from_rgb(49, 37, 17);
const AMBER_BORDER: Color32 = Color32::from_rgb(120, 84, 24);
const RED: Color32 = Color32::from_rgb(248, 113, 113);
const RED_BG: Color32 = Color32::from_rgb(48, 22, 27);
const RED_BORDER: Color32 = Color32::from_rgb(120, 45, 52);
const GREEN: Color32 = Color32::from_rgb(52, 211, 153);
const TRACK: Color32 = Color32::from_rgb(26, 40, 58);

const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 86_400_000;
const ROW_HEIGHT: f32 = 62.0;
const FOLDER_ROW_HEIGHT: f32 = 54.0;
const FOLDER_LIMIT: usize = 200;
const DELETED_ROW_HEIGHT: f32 = 30.0;

fn main() -> eframe::Result<()> {
    // Reading the NTFS journal needs administrator rights. Re-launch through
    // Windows' UAC prompt once; if the user declines, the app still opens and
    // explains what it needs.
    if !std::env::args().any(|arg| arg == "--elevated-attempt") && !usn::is_elevated() {
        if usn::relaunch_elevated() {
            return Ok(());
        }
    }

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1180.0, 800.0])
            .with_min_inner_size([940.0, 650.0])
            .with_title("FoldTrace")
            .with_app_id("foldtrace")
            .with_icon(make_icon()),
        ..Default::default()
    };

    eframe::run_native(
        "FoldTrace",
        options,
        Box::new(|cc| Ok(Box::new(FoldTraceApp::new(cc)))),
    )
}

// ---------------------------------------------------------------------------
// Time period helpers
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Period {
    Hour,
    SixHours,
    Day,
    Week,
    Month,
    Custom,
}

impl Period {
    const ALL: [Period; 6] = [
        Period::Hour,
        Period::SixHours,
        Period::Day,
        Period::Week,
        Period::Month,
        Period::Custom,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Hour => "Last hour",
            Self::SixHours => "Last 6 hours",
            Self::Day => "Last 24 hours",
            Self::Week => "Last 7 days",
            Self::Month => "Last 30 days",
            Self::Custom => "Custom",
        }
    }
}

fn parse_local_input(text: &str) -> Option<i64> {
    let trimmed = text.trim();
    for format in ["%Y-%m-%d %H:%M", "%Y-%m-%d %H:%M:%S"] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(trimmed, format) {
            if let Some(local) = Local.from_local_datetime(&naive).earliest() {
                return Some(local.timestamp_millis());
            }
        }
    }
    None
}

fn local_datetime(date: NaiveDate, hour: u32) -> DateTime<Local> {
    let naive = date
        .and_hms_opt(hour, 0, 0)
        .unwrap_or_else(|| date.and_hms_opt(0, 0, 0).expect("midnight is always valid"));
    Local.from_local_datetime(&naive).earliest().unwrap_or_else(Local::now)
}

fn format_timestamp(ms: i64, format: &str) -> String {
    match Local.timestamp_millis_opt(ms).single() {
        Some(local) => local.format(format).to_string(),
        None => format!("{} ms", ms),
    }
}

fn range_label(start_ms: i64, end_ms: i64) -> String {
    let start = Local.timestamp_millis_opt(start_ms).single();
    let end = Local.timestamp_millis_opt(end_ms).single();
    match (start, end) {
        (Some(s), Some(e)) if s.date_naive() == e.date_naive() => {
            format!("{} – {}", s.format("%b %d, %H:%M"), e.format("%H:%M"))
        }
        (Some(s), Some(e)) => format!(
            "{} – {}",
            s.format("%b %d, %H:%M"),
            e.format("%b %d, %H:%M")
        ),
        _ => format!("{} – {}", start_ms, end_ms),
    }
}

fn relative_time(ms: i64, now_ms: i64) -> String {
    let delta = (now_ms - ms).max(0) / 1000;
    if delta < 10 {
        "just now".to_string()
    } else if delta < 60 {
        format!("{delta}s ago")
    } else if delta < 3600 {
        let minutes = delta / 60;
        format!("{minutes}m ago")
    } else if delta < 86_400 {
        let hours = delta / 3600;
        let minutes = (delta % 3600) / 60;
        if minutes == 0 {
            format!("{hours}h ago")
        } else {
            format!("{hours}h {minutes}m ago")
        }
    } else {
        let days = delta / 86_400;
        let hours = (delta % 86_400) / 3600;
        if days < 7 {
            if hours == 0 {
                format!("{days}d ago")
            } else {
                format!("{days}d {hours}h ago")
            }
        } else {
            format_timestamp(ms, "%b %d, %H:%M")
        }
    }
}

fn format_scan_time(ms: u128) -> String {
    if ms < 1000 {
        if ms == 0 {
            "<1 ms".to_string()
        } else {
            format!("{ms} ms")
        }
    } else {
        format!("{:.2} s", ms as f64 / 1000.0)
    }
}

fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit = 0usize;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if value >= 100.0 {
        format!("{value:.0} {}", UNITS[unit])
    } else if value >= 10.0 {
        format!("{value:.1} {}", UNITS[unit])
    } else {
        format!("{value:.2} {}", UNITS[unit])
    }
}

fn truncate_end(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    let kept: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{kept}…")
}

fn truncate_start(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    let kept: String = text
        .chars()
        .skip(count.saturating_sub(max_chars.saturating_sub(1)))
        .collect();
    format!("…{kept}")
}

fn kind_color(kind: ChangeKind) -> Color32 {
    match kind {
        ChangeKind::Created => GREEN,
        ChangeKind::Grew => AMBER,
        ChangeKind::Rewritten => BLUE,
        ChangeKind::Shrunk => PURPLE,
        ChangeKind::Moved => Color32::from_rgb(196, 181, 253),
        ChangeKind::Linked => ACCENT,
        ChangeKind::Changed => MUTED,
    }
}

// ---------------------------------------------------------------------------
// Application
// ---------------------------------------------------------------------------

enum ScanMsg {
    Progress(u64, u64),
    Done(Box<ScanResult>),
    Failed(String),
}

struct FoldTraceApp {
    drives: Vec<DriveInfo>,
    selected_drive: usize,
    period: Period,
    custom_from: String,
    custom_to: String,
    scanning: bool,
    progress: (u64, u64),
    receiver: Option<Receiver<ScanMsg>>,
    result: Option<ScanResult>,
    error: Option<String>,
    is_admin: bool,
    view: ResultView,
}

impl FoldTraceApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        configure_style(&cc.egui_ctx);
        let drives = usn::list_ntfs_drives();
        let now = Local::now();
        let mut app = Self {
            drives,
            selected_drive: 0,
            period: Period::Day,
            custom_from: (now - ChronoDuration::hours(24))
                .format("%Y-%m-%d %H:%M")
                .to_string(),
            custom_to: now.format("%Y-%m-%d %H:%M").to_string(),
            scanning: false,
            progress: (0, 0),
            receiver: None,
            result: None,
            error: None,
            is_admin: usn::is_elevated(),
            view: ResultView::Folders,
        };
        if !app.drives.is_empty() {
            app.start_scan(&cc.egui_ctx);
        }
        app
    }

    fn custom_range(&self) -> Option<(i64, i64)> {
        let start = parse_local_input(&self.custom_from)?;
        let end = parse_local_input(&self.custom_to)?;
        (start < end).then_some((start, end))
    }

    fn custom_valid(&self) -> bool {
        self.period != Period::Custom || self.custom_range().is_some()
    }

    fn selected_range(&self, now_ms: i64) -> Option<(i64, i64)> {
        match self.period {
            Period::Hour => Some((now_ms - HOUR_MS, now_ms)),
            Period::SixHours => Some((now_ms - 6 * HOUR_MS, now_ms)),
            Period::Day => Some((now_ms - DAY_MS, now_ms)),
            Period::Week => Some((now_ms - 7 * DAY_MS, now_ms)),
            Period::Month => Some((now_ms - 30 * DAY_MS, now_ms)),
            Period::Custom => self.custom_range(),
        }
    }

    fn set_quick_range(&mut self, kind: QuickRange) {
        let now = Local::now();
        let today = local_datetime(now.date_naive(), 0);
        let days_since_monday = now.weekday().num_days_from_monday() as i64;
        let this_week_start =
            local_datetime((now - ChronoDuration::days(days_since_monday)).date_naive(), 0);
        let (start, end) = match kind {
            QuickRange::Today => (today, now),
            QuickRange::Yesterday => (today - ChronoDuration::days(1), today),
            QuickRange::ThisWeek => (this_week_start, now),
            QuickRange::LastWeek => (
                this_week_start - ChronoDuration::days(7),
                this_week_start,
            ),
        };
        self.custom_from = start.format("%Y-%m-%d %H:%M").to_string();
        self.custom_to = end.format("%Y-%m-%d %H:%M").to_string();
    }

    fn start_scan(&mut self, ctx: &egui::Context) {
        let Some(drive) = self.drives.get(self.selected_drive).cloned() else {
            return;
        };
        let now_ms = Utc::now().timestamp_millis();
        let Some((start_ms, end_ms)) = self.selected_range(now_ms) else {
            self.scanning = false;
            self.result = None;
            self.error = Some(
                "Enter valid dates in YYYY-MM-DD HH:MM format. The start must be earlier than the end."
                    .to_string(),
            );
            return;
        };

        let (tx, rx) = mpsc::channel();
        self.receiver = Some(rx);
        self.scanning = true;
        self.progress = (0, 0);
        self.result = None;
        self.error = None;

        let repaint_ctx = ctx.clone();
        thread::spawn(move || {
            let progress_tx = tx.clone();
            let progress_ctx = repaint_ctx.clone();
            let scan = usn::scan_drive(
                &drive,
                start_ms,
                end_ms,
                &mut |done, total| {
                    let _ = progress_tx.send(ScanMsg::Progress(done, total));
                    progress_ctx.request_repaint();
                },
            );
            let message = match scan {
                Ok(result) => ScanMsg::Done(Box::new(result)),
                Err(error) => ScanMsg::Failed(error.to_string()),
            };
            let _ = tx.send(message);
            repaint_ctx.request_repaint();
        });
    }

    fn poll_scan(&mut self, ctx: &egui::Context) {
        let Some(receiver) = &self.receiver else {
            return;
        };
        let mut outcome: Option<Result<Box<ScanResult>, String>> = None;
        let mut disconnected = false;

        loop {
            match receiver.try_recv() {
                Ok(ScanMsg::Progress(done, total)) => self.progress = (done, total),
                Ok(ScanMsg::Done(result)) => outcome = Some(Ok(result)),
                Ok(ScanMsg::Failed(message)) => outcome = Some(Err(message)),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    disconnected = true;
                    break;
                }
            }
        }

        if let Some(outcome) = outcome {
            self.scanning = false;
            self.receiver = None;
            match outcome {
                Ok(result) => {
                    self.result = Some(*result);
                    self.error = None;
                }
                Err(message) => {
                    self.result = None;
                    self.error = Some(message);
                }
            }
            ctx.request_repaint();
        } else if disconnected {
            self.scanning = false;
            self.receiver = None;
            if self.error.is_none() {
                self.error = Some("The scan stopped before it finished. Try again.".to_string());
            }
            ctx.request_repaint();
        }
    }

    fn body_ui(&mut self, ui: &mut Ui) {
        self.header_ui(ui);

        if !self.is_admin {
            if admin_banner(ui) && usn::relaunch_elevated() {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                return;
            }
            ui.add_space(8.0);
        }

        if self.drives.is_empty() {
            info_card(
                ui,
                "No NTFS drives found",
                "FoldTrace can scan local NTFS drives only. Connect an NTFS drive or open the app on a Windows PC with a local NTFS partition.",
            );
            return;
        }

        self.drive_row_ui(ui);
        ui.add_space(6.0);
        self.period_row_ui(ui);
        ui.add_space(10.0);
        self.results_area_ui(ui);
    }

    fn header_ui(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            paint_logo(ui, 46.0);
            ui.add_space(8.0);
            ui.vertical(|ui| {
                ui.add_space(1.0);
                ui.label(RichText::new("FoldTrace").size(26.0).strong().color(TEXT));
                ui.label(
                    RichText::new("See what filled your drive, and when.")
                        .size(13.0)
                        .color(MUTED),
                );
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                badge(ui, "NTFS JOURNAL  ·  ON-DEMAND", ACCENT, ACCENT_DIM);
                ui.add_space(6.0);
                if self.is_admin {
                    badge(
                        ui,
                        "ADMINISTRATOR",
                        Color32::from_rgb(134, 239, 172),
                        Color32::from_rgb(17, 48, 35),
                    );
                } else {
                    badge(ui, "LIMITED ACCESS", AMBER, AMBER_BG);
                }
            });
        });
        ui.add_space(14.0);
    }

    fn drive_row_ui(&mut self, ui: &mut Ui) {
        let drives = self.drives.clone();
        let clickable = !self.scanning;
        let mut chosen: Option<usize> = None;

        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
            row_label(ui, "DRIVE", 60.0);
            for (index, drive) in drives.iter().enumerate() {
                let response = drive_card(ui, drive, index == self.selected_drive, clickable);
                if clickable && response.clicked() {
                    chosen = Some(index);
                }
            }
        });

        if let Some(index) = chosen {
            self.selected_drive = index;
            self.start_scan(ui.ctx());
        }
    }

    fn period_row_ui(&mut self, ui: &mut Ui) {
        let enabled = !self.scanning;
        let valid = self.custom_valid();
        let mut apply = false;

        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing = vec2(7.0, 8.0);
            row_label(ui, "WHEN", 34.0);
            for period in Period::ALL {
                if chip(ui, period.label(), self.period == period, enabled) {
                    self.period = period;
                    apply = true;
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if scan_button(ui, enabled && valid).clicked() {
                    apply = true;
                }
            });
        });

        if self.period == Period::Custom {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
                row_label(ui, "", 28.0);
                ui.label(RichText::new("From").size(12.0).color(MUTED));
                ui.add_enabled(
                    enabled,
                    TextEdit::singleline(&mut self.custom_from)
                        .desired_width(158.0)
                        .hint_text("YYYY-MM-DD HH:MM"),
                );
                ui.add_space(2.0);
                ui.label(RichText::new("To").size(12.0).color(MUTED));
                ui.add_enabled(
                    enabled,
                    TextEdit::singleline(&mut self.custom_to)
                        .desired_width(158.0)
                        .hint_text("YYYY-MM-DD HH:MM"),
                );
                ui.add_space(6.0);
                if small_chip(ui, "Today", enabled) {
                    self.set_quick_range(QuickRange::Today);
                }
                if small_chip(ui, "Yesterday", enabled) {
                    self.set_quick_range(QuickRange::Yesterday);
                }
                if small_chip(ui, "This week", enabled) {
                    self.set_quick_range(QuickRange::ThisWeek);
                }
                if small_chip(ui, "Last week", enabled) {
                    self.set_quick_range(QuickRange::LastWeek);
                }
            });

            if !valid {
                ui.label(
                    RichText::new(
                        "Use YYYY-MM-DD HH:MM in local time. Start must be earlier than end.",
                    )
                    .size(11.5)
                    .color(RED),
                );
            } else if let Some((start, end)) = self.custom_range() {
                ui.label(
                    RichText::new(format!(
                        "Local time: {} to {}. Press Scan this drive to apply.",
                        format_timestamp(start, "%b %d, %Y %H:%M"),
                        format_timestamp(end, "%b %d, %Y %H:%M")
                    ))
                    .size(11.5)
                    .color(FAINT),
                );
            }
        }

        if apply {
            self.start_scan(ui.ctx());
        }
    }

    fn results_area_ui(&mut self, ui: &mut Ui) {
        if self.scanning {
            self.scanning_card(ui);
            return;
        }
        if let Some(error) = &self.error {
            error_card(ui, error);
            return;
        }
        if let Some(result) = &self.result {
            results_ui(ui, result, &mut self.view);
            return;
        }
        info_card(
            ui,
            "Ready when you are",
            "Pick a drive and a period, then press Scan. FoldTrace shows the files that still hold space and changed during that period.",
        );
    }

    fn scanning_card(&self, ui: &mut Ui) {
        Frame::NONE
            .fill(CARD)
            .corner_radius(CornerRadius::same(16))
            .stroke(Stroke::new(1.0_f32, BORDER))
            .inner_margin(Margin::symmetric(20, 18))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.add(egui::Spinner::new().size(22.0).color(ACCENT));
                    ui.add_space(8.0);
                    ui.vertical(|ui| {
                        let drive = self
                            .drives
                            .get(self.selected_drive)
                            .map(|drive| drive.letter.as_str())
                            .unwrap_or("drive");
                        ui.label(
                            RichText::new(format!("Scanning {drive}  ·  {}", self.period.label()))
                                .size(15.0)
                                .strong()
                                .color(TEXT),
                        );
                        let (done, total) = self.progress;
                        let status = if total > 0 {
                            format!(
                                "Checking current file sizes… {} of {}",
                                done.min(total),
                                total
                            )
                        } else {
                            "Reading the NTFS change journal…".to_string()
                        };
                        ui.label(RichText::new(status).size(12.5).color(MUTED));
                    });
                });
                ui.add_space(12.0);
                let (done, total) = self.progress;
                let fraction = if total > 0 {
                    (done as f32 / total as f32).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                ui.add(
                    egui::ProgressBar::new(fraction)
                        .desired_width(ui.available_width())
                        .fill(ACCENT)
                        .animate(true),
                );
            });
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ResultView {
    Folders,
    Files,
    Deleted,
}

#[derive(Clone, Copy)]
enum QuickRange {
    Today,
    Yesterday,
    ThisWeek,
    LastWeek,
}

impl eframe::App for FoldTraceApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_scan(ctx);
        if self.scanning {
            ctx.request_repaint_after(StdDuration::from_millis(80));
        }
        CentralPanel::default()
            .frame(
                Frame::NONE
                    .fill(BG)
                    .inner_margin(Margin::symmetric(28, 18)),
            )
            .show(ctx, |ui| {
                self.body_ui(ui);
            });
    }
}

// ---------------------------------------------------------------------------
// Shared widgets
// ---------------------------------------------------------------------------

fn configure_style(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = BG;
    visuals.window_fill = CARD;
    visuals.faint_bg_color = CARD;
    visuals.extreme_bg_color = Color32::from_rgb(9, 15, 25);
    visuals.selection.bg_fill = ACCENT_DIM;
    visuals.selection.stroke = Stroke::new(1.0_f32, ACCENT);
    visuals.override_text_color = Some(TEXT);
    visuals.window_stroke = Stroke::new(1.0_f32, BORDER);
    visuals.widgets.noninteractive.bg_fill = CARD;
    visuals.widgets.inactive.bg_fill = CARD;
    visuals.widgets.inactive.weak_bg_fill = CARD;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, BORDER);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT);
    visuals.widgets.hovered.bg_fill = CARD_HOVER;
    visuals.widgets.hovered.weak_bg_fill = CARD_HOVER;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, ACCENT);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, TEXT);
    visuals.widgets.active.bg_fill = ACCENT_DIM;
    visuals.widgets.active.weak_bg_fill = ACCENT_DIM;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, ACCENT);
    ctx.set_visuals(visuals);
    ctx.style_mut(|style| {
        style.spacing.item_spacing = vec2(8.0, 8.0);
        style.spacing.button_padding = vec2(12.0, 7.0);
    });
}

fn badge(ui: &mut Ui, text: &str, fg: Color32, bg: Color32) {
    Frame::NONE
        .fill(bg)
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::symmetric(11, 5))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(10.5).strong().color(fg));
        });
}

fn chip(ui: &mut Ui, text: &str, selected: bool, enabled: bool) -> bool {
    let (fill, color, border) = if selected {
        (ACCENT_DIM, ACCENT, ACCENT)
    } else if enabled {
        (CARD, MUTED, BORDER)
    } else {
        (CARD, FAINT, BORDER)
    };
    let button = egui::Button::new(RichText::new(text).size(13.0).color(color))
        .fill(fill)
        .stroke(Stroke::new(1.0_f32, border))
        .corner_radius(CornerRadius::same(17))
        .min_size(vec2(0.0, 34.0));
    ui.add_enabled(enabled, button).clicked()
}

fn small_chip(ui: &mut Ui, text: &str, enabled: bool) -> bool {
    let button = egui::Button::new(RichText::new(text).size(11.5).color(MUTED))
        .fill(CARD)
        .stroke(Stroke::new(1.0_f32, BORDER))
        .corner_radius(CornerRadius::same(13))
        .min_size(vec2(0.0, 28.0));
    ui.add_enabled(enabled, button).clicked()
}

fn scan_button(ui: &mut Ui, enabled: bool) -> Response {
    let button = egui::Button::new(
        RichText::new("Scan this drive")
            .size(13.5)
            .strong()
            .color(ON_ACCENT),
    )
    .fill(ACCENT)
    .stroke(Stroke::NONE)
    .corner_radius(CornerRadius::same(10))
    .min_size(vec2(154.0, 36.0));
    ui.add_enabled(enabled, button)
}

fn row_label(ui: &mut Ui, text: &str, height: f32) {
    let (rect, _) = ui.allocate_exact_size(vec2(52.0, height), Sense::hover());
    ui.painter().text(
        pos2(rect.left() + 2.0, rect.center().y),
        Align2::LEFT_CENTER,
        text,
        FontId::proportional(10.0),
        FAINT,
    );
}

fn drive_card(ui: &mut Ui, drive: &DriveInfo, selected: bool, enabled: bool) -> Response {
    let size = vec2(200.0, 60.0);
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, response) = ui.allocate_exact_size(size, sense);
    if enabled && response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }

    let painter = ui.painter_at(rect);
    let fill = if selected {
        CARD_SELECTED
    } else if enabled && response.hovered() {
        CARD_HOVER
    } else {
        CARD
    };
    let border = if selected {
        ACCENT
    } else if enabled && response.hovered() {
        Color32::from_rgb(55, 78, 104)
    } else {
        BORDER
    };
    let corner = CornerRadius::same(13);
    painter.rect_filled(rect, corner, fill);
    painter.rect_stroke(rect, corner, Stroke::new(1.0_f32, border), StrokeKind::Inside);

    let left = rect.left() + 13.0;
    let right = rect.right() - 13.0;
    let top = rect.top();

    painter.text(
        pos2(left, top + 8.0),
        Align2::LEFT_TOP,
        &drive.letter,
        FontId::proportional(16.0),
        if selected { ACCENT } else { TEXT },
    );

    let free_label = format!("{} free", human_bytes(drive.free_bytes));
    let free_width = free_label.chars().count() as f32 * 6.0;
    let label_width = (right - left - 32.0 - free_width - 8.0).max(24.0);
    let label = truncate_end(&drive.label, (label_width / 6.2) as usize);
    painter.text(
        pos2(left + 30.0, top + 10.0),
        Align2::LEFT_TOP,
        label,
        FontId::proportional(11.0),
        MUTED,
    );
    painter.text(
        pos2(right, top + 10.0),
        Align2::RIGHT_TOP,
        free_label,
        FontId::proportional(11.0),
        MUTED,
    );

    let used_bytes = drive.total_bytes.saturating_sub(drive.free_bytes);
    let used_fraction = if drive.total_bytes > 0 {
        (used_bytes as f64 / drive.total_bytes as f64).clamp(0.0, 1.0) as f32
    } else {
        0.0
    };
    let bar_rect = Rect::from_min_size(pos2(left, top + 31.0), vec2(right - left, 5.0));
    painter.rect_filled(bar_rect, CornerRadius::same(2), TRACK);
    let fill_width = (bar_rect.width() * used_fraction).max(0.0);
    if fill_width > 0.5 {
        let fill_rect = Rect::from_min_size(bar_rect.min, vec2(fill_width, bar_rect.height()));
        painter.rect_filled(
            fill_rect,
            CornerRadius::same(2),
            if used_fraction > 0.9 {
                RED
            } else if selected {
                ACCENT
            } else {
                BLUE
            },
        );
    }

    let bottom = format!(
        "{} used · {}% full",
        human_bytes(used_bytes),
        (used_fraction * 100.0).round() as u32
    );
    painter.text(
        pos2(left, top + 40.0),
        Align2::LEFT_TOP,
        truncate_end(&bottom, ((right - left) / 5.4) as usize),
        FontId::proportional(10.0),
        FAINT,
    );

    response
}

fn admin_banner(ui: &mut Ui) -> bool {
    let mut clicked = false;
    Frame::NONE
        .fill(AMBER_BG)
        .corner_radius(CornerRadius::same(12))
        .stroke(Stroke::new(1.0_f32, AMBER_BORDER))
        .inner_margin(Margin::symmetric(16, 9))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Administrator rights are needed to read the NTFS journal.")
                        .size(12.5)
                        .color(AMBER),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let button = egui::Button::new(
                        RichText::new("Restart as administrator")
                            .size(12.0)
                            .strong()
                            .color(AMBER),
                    )
                    .fill(Color32::from_rgb(72, 53, 22))
                    .stroke(Stroke::new(1.0_f32, AMBER_BORDER))
                    .corner_radius(CornerRadius::same(8));
                    if ui.add(button).clicked() {
                        clicked = true;
                    }
                });
            });
        });
    clicked
}

fn info_card(ui: &mut Ui, title: &str, text: &str) {
    Frame::NONE
        .fill(CARD)
        .corner_radius(CornerRadius::same(16))
        .stroke(Stroke::new(1.0_f32, BORDER))
        .inner_margin(Margin::symmetric(22, 20))
        .show(ui, |ui| {
            ui.label(RichText::new(title).size(17.0).strong().color(TEXT));
            ui.add_space(4.0);
            ui.add(egui::Label::new(RichText::new(text).size(13.0).color(MUTED)).wrap());
        });
}

fn error_card(ui: &mut Ui, error: &str) {
    Frame::NONE
        .fill(RED_BG)
        .corner_radius(CornerRadius::same(16))
        .stroke(Stroke::new(1.0_f32, RED_BORDER))
        .inner_margin(Margin::symmetric(20, 16))
        .show(ui, |ui| {
            ui.label(
                RichText::new("Could not scan this drive")
                    .size(15.0)
                    .strong()
                    .color(RED),
            );
            ui.add_space(3.0);
            ui.add(egui::Label::new(RichText::new(error).size(12.5).color(TEXT)).wrap());
        });
}

fn stat_card(
    ui: &mut Ui,
    width: f32,
    label: &str,
    value: &str,
    sub: &str,
    accent: Color32,
) {
    let (rect, _) = ui.allocate_exact_size(vec2(width, 86.0), Sense::hover());
    let painter = ui.painter_at(rect);
    let corner = CornerRadius::same(14);
    painter.rect_filled(rect, corner, CARD);
    painter.rect_stroke(rect, corner, Stroke::new(1.0_f32, BORDER), StrokeKind::Inside);

    // Thin accent mark on the left edge.
    let mark = Rect::from_min_size(pos2(rect.left() + 0.0, rect.top() + 16.0), vec2(3.0, 24.0));
    painter.rect_filled(mark, CornerRadius::same(2), accent);

    let left = rect.left() + 16.0;
    let right = rect.right() - 14.0;
    let max_chars = ((right - left) / 6.1).max(8.0) as usize;
    painter.text(
        pos2(left, rect.top() + 12.0),
        Align2::LEFT_TOP,
        label,
        FontId::proportional(10.0),
        FAINT,
    );
    painter.text(
        pos2(left, rect.top() + 28.0),
        Align2::LEFT_TOP,
        truncate_end(value, max_chars),
        FontId::proportional(24.0),
        if label == "NEW FILES" { accent } else { TEXT },
    );
    painter.text(
        pos2(left, rect.top() + 62.0),
        Align2::LEFT_TOP,
        truncate_end(sub, max_chars),
        FontId::proportional(11.0),
        MUTED,
    );
}

fn results_ui(ui: &mut Ui, result: &ScanResult, view: &mut ResultView) {
    let now_ms = Utc::now().timestamp_millis();
    let gap = 10.0;
    let card_width = ((ui.available_width() - gap * 3.0) / 4.0).max(150.0);

    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing = vec2(gap, 0.0);
        stat_card(
            ui,
            card_width,
            "NEW FILES",
            &human_bytes(result.new_bytes),
            &format!("{} created in this period", result.new_files),
            ACCENT,
        );
        stat_card(
            ui,
            card_width,
            "FILES THAT GREW",
            &human_bytes(result.grown_bytes),
            &format!("{} files · size now", result.grown_files),
            AMBER,
        );
        stat_card(
            ui,
            card_width,
            "OTHER CHANGES",
            &human_bytes(result.other_bytes),
            &format!("{} files · size now", result.other_files),
            BLUE,
        );
        stat_card(
            ui,
            card_width,
            "DELETED FILES",
            &result.deleted.len().to_string(),
            "Windows does not keep their size",
            PURPLE,
        );
    });
    ui.add_space(10.0);

    if result.partial || result.journal_first_ms.is_none() {
        let message = match result.journal_first_ms {
            Some(first) if result.partial => {
                let mut text = format!(
                    "Windows keeps only recent journal history. The oldest change on this drive is from {}. FoldTrace does not see changes before that.",
                    format_timestamp(first, "%b %d, %Y %H:%M")
                );
                if result.files.is_empty() {
                    text.push_str(" Pick a later start time.");
                }
                text
            }
            None => {
                "This drive's journal has no records yet. Make a file change on the drive, then scan again."
                    .to_string()
            }
            _ => String::new(),
        };
        if !message.is_empty() {
            Frame::NONE
                .fill(AMBER_BG)
                .corner_radius(CornerRadius::same(12))
                .stroke(Stroke::new(1.0_f32, AMBER_BORDER))
                .inner_margin(Margin::symmetric(16, 8))
                .show(ui, |ui| {
                    ui.add(
                        egui::Label::new(RichText::new(message).size(12.0).color(AMBER)).wrap(),
                    );
                });
            ui.add_space(8.0);
        }
    }

    if result.deleted.is_empty() && *view == ResultView::Deleted {
        *view = ResultView::Folders;
    }

    let card_height = ui.available_height().max(140.0);
    Frame::NONE
        .fill(CARD)
        .corner_radius(CornerRadius::same(16))
        .stroke(Stroke::new(1.0_f32, BORDER))
        .inner_margin(Margin::same(0))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.set_height((card_height - 2.0).max(110.0));
            ui.add_space(11.0);
            ui.horizontal(|ui| {
                ui.add_space(16.0);
                ui.spacing_mut().item_spacing = vec2(6.0, 0.0);
                if tab_button(ui, "Where the space went", *view == ResultView::Folders) {
                    *view = ResultView::Folders;
                }
                if tab_button(ui, &format!("Files ({})", result.files.len()), *view == ResultView::Files) {
                    *view = ResultView::Files;
                }
                if !result.deleted.is_empty()
                    && tab_button(ui, &format!("Deleted ({})", result.deleted.len()), *view == ResultView::Deleted)
                {
                    *view = ResultView::Deleted;
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add_space(16.0);
                    let mut meta = format!(
                        "{} · scanned in {}",
                        range_label(result.start_ms, result.end_ms),
                        format_scan_time(result.duration_ms)
                    );
                    meta.push_str(&format!(" · {} journal records", result.records_read));
                    if result.unreadable_count > 0 {
                        meta.push_str(&format!(" · {} locked", result.unreadable_count));
                    }
                    ui.label(RichText::new(meta).size(11.0).color(FAINT));
                });
            });
            ui.add_space(8.0);

            match *view {
                ResultView::Folders => {
                    ui.horizontal(|ui| {
                        ui.add_space(18.0);
                        ui.label(
                            RichText::new(
                                "Folders sorted by size of new files. Click one to open it in File Explorer.",
                            )
                            .size(11.0)
                            .color(FAINT),
                        );
                    });
                    ui.add_space(4.0);
                    folder_header(ui);
                    ui.add_space(1.0);
                    if result.folders.is_empty() {
                        empty_results_ui(ui, result);
                    } else {
                        let max_total = result
                            .folders
                            .iter()
                            .map(|folder| folder.total_bytes)
                            .max()
                            .unwrap_or(1)
                            .max(1);
                        let scroll_height = ui.available_height().max(60.0);
                        ui.spacing_mut().item_spacing.y = 0.0;
                        let shown = result.folders.len().min(FOLDER_LIMIT);
                        ScrollArea::vertical()
                            .id_salt("folders")
                            .max_height(scroll_height)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                for folder in result.folders.iter().take(shown) {
                                    folder_row(ui, folder, max_total);
                                }
                                if result.folders.len() > shown {
                                    ui.vertical_centered(|ui| {
                                        ui.add_space(8.0);
                                        ui.label(
                                            RichText::new(format!(
                                                "Showing the top {} of {} folders by new files.",
                                                shown,
                                                result.folders.len()
                                            ))
                                            .size(11.0)
                                            .color(FAINT),
                                        );
                                    });
                                }
                            });
                    }
                }
                ResultView::Files => {
                    if result.files.is_empty() {
                        empty_results_ui(ui, result);
                    } else {
                        column_header(ui);
                        ui.add_space(2.0);
                        let scroll_height = ui.available_height().max(60.0);
                        ui.spacing_mut().item_spacing.y = 0.0;
                        ScrollArea::vertical()
                            .id_salt("files")
                            .max_height(scroll_height)
                            .auto_shrink([false, false])
                            .show_rows(ui, ROW_HEIGHT, result.files.len(), |ui, range| {
                                for index in range {
                                    file_row(
                                        ui,
                                        &result.files[index],
                                        result.total_bytes,
                                        index,
                                        now_ms,
                                    );
                                }
                            });
                    }
                }
                ResultView::Deleted => {
                    ui.horizontal(|ui| {
                        ui.add_space(18.0);
                        ui.label(
                            RichText::new(
                                "Files deleted in this period. Windows does not keep the size of deleted files.",
                            )
                            .size(11.0)
                            .color(FAINT),
                        );
                    });
                    ui.add_space(4.0);
                    let scroll_height = ui.available_height().max(60.0);
                    ui.spacing_mut().item_spacing.y = 0.0;
                    ScrollArea::vertical()
                        .id_salt("deleted")
                        .max_height(scroll_height)
                        .auto_shrink([false, false])
                        .show_rows(ui, DELETED_ROW_HEIGHT, result.deleted.len(), |ui, range| {
                            for index in range {
                                deleted_row(ui, &result.deleted[index]);
                            }
                        });
                }
            }
        });
}

fn tab_button(ui: &mut Ui, text: &str, selected: bool) -> bool {
    let button = egui::Button::new(
        RichText::new(text)
            .size(12.5)
            .strong()
            .color(if selected { ON_ACCENT } else { MUTED }),
    )
    .fill(if selected { ACCENT } else { Color32::TRANSPARENT })
    .stroke(if selected {
        Stroke::NONE
    } else {
        Stroke::new(1.0_f32, BORDER)
    })
    .corner_radius(CornerRadius::same(9))
    .min_size(vec2(0.0, 30.0));
    ui.add(button).clicked()
}

fn folder_header(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::hover());
    let painter = ui.painter_at(rect);
    let left = rect.left() + 18.0;
    let right = rect.right() - 16.0;
    let now_right = right - 4.0;
    let now_left = now_right - 104.0;
    let new_right = now_left - 14.0;
    let y = rect.center().y;
    let font = FontId::proportional(9.5);
    painter.text(pos2(left, y), Align2::LEFT_CENTER, "FOLDER", font.clone(), FAINT);
    painter.text(pos2(new_right, y), Align2::RIGHT_CENTER, "NEW FILES", font.clone(), FAINT);
    painter.text(pos2(now_right, y), Align2::RIGHT_CENTER, "SIZE NOW", font, FAINT);
}

fn folder_row(ui: &mut Ui, folder: &FolderSummary, max_total: u64) {
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(vec2(width, FOLDER_ROW_HEIGHT), Sense::click());
    if response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let painter = ui.painter_at(rect);
    if response.hovered() {
        let highlight = rect.shrink2(vec2(6.0, 2.0));
        painter.rect_filled(highlight, CornerRadius::same(10), CARD_HOVER);
    }

    let left = rect.left() + 18.0;
    let right = rect.right() - 16.0;
    let top = rect.top();
    let now_right = right - 4.0;
    let now_left = now_right - 104.0;
    let new_right = now_left - 14.0;
    let new_left = new_right - 112.0;
    let path_right = (new_left - 16.0).max(left + 80.0);
    let path_width = (path_right - left).max(60.0);

    let path_clip = Rect::from_min_max(pos2(left, rect.top()), pos2(path_right, rect.bottom())).intersect(rect);
    let text_painter = painter.with_clip_rect(path_clip);
    let path = truncate_start(&folder.folder, (path_width / 7.0).max(8.0) as usize);
    text_painter.text(
        pos2(left, top + 8.0),
        Align2::LEFT_TOP,
        path,
        FontId::proportional(13.5),
        TEXT,
    );

    let sub = if folder.new_files > 0 {
        format!("{} new files · {} changed files", folder.new_files, folder.files)
    } else {
        format!("{} changed files", folder.files)
    };
    text_painter.text(
        pos2(left, top + 28.0),
        Align2::LEFT_TOP,
        truncate_end(&sub, (path_width / 5.9).max(10.0) as usize),
        FontId::proportional(10.5),
        MUTED,
    );

    // Bar: all changed size in a dim tone, the new-file part in accent.
    let bar_rect = Rect::from_min_max(pos2(left, top + 45.0), pos2(path_right, top + 48.0));
    painter.rect_filled(bar_rect, CornerRadius::same(2), TRACK);
    let share = |bytes: u64| -> f32 {
        if max_total > 0 {
            (bytes as f64 / max_total as f64).clamp(0.0, 1.0) as f32
        } else {
            0.0
        }
    };
    let total_share = share(folder.total_bytes);
    if total_share > 0.0 {
        let bar_width = (bar_rect.width() * total_share).max(2.0).min(bar_rect.width());
        let fill = Rect::from_min_size(bar_rect.min, vec2(bar_width, bar_rect.height()));
        painter.rect_filled(fill, CornerRadius::same(2), Color32::from_rgb(40, 82, 116));
    }
    let new_share = share(folder.new_bytes);
    if new_share > 0.0 {
        let bar_width = (bar_rect.width() * new_share).max(2.0).min(bar_rect.width());
        let fill = Rect::from_min_size(bar_rect.min, vec2(bar_width, bar_rect.height()));
        painter.rect_filled(fill, CornerRadius::same(2), ACCENT);
    }

    if folder.new_bytes > 0 {
        painter.text(
            pos2(new_right, top + 9.0),
            Align2::RIGHT_TOP,
            format!("+{}", human_bytes(folder.new_bytes)),
            FontId::proportional(14.5),
            ACCENT,
        );
    } else {
        painter.text(
            pos2(new_right, top + 9.0),
            Align2::RIGHT_TOP,
            "—",
            FontId::proportional(14.5),
            FAINT,
        );
    }
    painter.text(
        pos2(now_right, top + 11.0),
        Align2::RIGHT_TOP,
        human_bytes(folder.total_bytes),
        FontId::proportional(12.0),
        MUTED,
    );

    if response.clicked() {
        open_folder(&folder.folder);
    }
}

fn deleted_row(ui: &mut Ui, path: &str) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), DELETED_ROW_HEIGHT), Sense::hover());
    let painter = ui.painter_at(rect);
    let left = rect.left() + 18.0;
    let right = rect.right() - 16.0;
    let text = truncate_start(path, ((right - left) / 6.1).max(10.0) as usize);
    painter.text(
        pos2(left, rect.center().y),
        Align2::LEFT_CENTER,
        text,
        FontId::proportional(12.0),
        MUTED,
    );
}

fn open_folder(path: &str) {
    let _ = Command::new("explorer.exe")
        .raw_arg(format!("\"{}\"", path))
        .spawn();
}

fn column_header(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::hover());
    let painter = ui.painter_at(rect);
    let left = rect.left() + 18.0;
    // Scroll rows are narrower by the scrollbar width, so align from the right with that offset.
    let right = rect.right() - 18.0;
    let action_left = right - 62.0;
    let size_right = action_left - 14.0;
    let size_left = size_right - 112.0;
    let when_left = size_left - 12.0 - 144.0;
    let kind_left = when_left - 12.0 - 96.0;
    let y = rect.center().y;
    let font = FontId::proportional(9.5);
    painter.text(pos2(left, y), Align2::LEFT_CENTER, "FILE", font.clone(), FAINT);
    painter.text(pos2(kind_left, y), Align2::LEFT_CENTER, "CHANGE", font.clone(), FAINT);
    painter.text(pos2(when_left, y), Align2::LEFT_CENTER, "LAST CHANGE", font.clone(), FAINT);
    painter.text(pos2(size_right, y), Align2::RIGHT_CENTER, "SIZE", font, FAINT);
}

fn file_row(
    ui: &mut Ui,
    file: &FileChange,
    total_bytes: u64,
    index: usize,
    now_ms: i64,
) {
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(vec2(width, ROW_HEIGHT), Sense::hover());
    let hovered = response.hovered();
    let painter = ui.painter_at(rect);

    if hovered {
        let highlight = rect.shrink2(vec2(6.0, 2.0));
        painter.rect_filled(highlight, CornerRadius::same(10), CARD_HOVER);
    }

    let left = rect.left() + 18.0;
    let right = rect.right() - 10.0;
    let top = rect.top();

    let action_rect = Rect::from_min_size(pos2(right - 62.0, top + 17.0), vec2(62.0, 28.0));
    let size_right = action_rect.left() - 14.0;
    let size_left = size_right - 112.0;
    let when_left = size_left - 12.0 - 144.0;
    let kind_left = when_left - 12.0 - 96.0;

    let name_area_width = (kind_left - 16.0 - left).max(80.0);
    let name = truncate_end(&file.name, (name_area_width / 7.2).max(8.0) as usize);
    let path = truncate_start(&file.path, (name_area_width / 5.9).max(10.0) as usize);

    let name_clip = Rect::from_min_max(
        pos2(left, rect.top()),
        pos2((kind_left - 16.0).max(left + 20.0), rect.bottom()),
    );
    let name_painter = painter.with_clip_rect(name_clip.intersect(rect));
    name_painter.text(
        pos2(left, top + 11.0),
        Align2::LEFT_TOP,
        name,
        FontId::proportional(14.5),
        TEXT,
    );
    name_painter.text(
        pos2(left, top + 32.0),
        Align2::LEFT_TOP,
        path,
        FontId::proportional(11.0),
        MUTED,
    );

    let color = kind_color(file.kind);
    painter.text(
        pos2(kind_left, top + 15.0),
        Align2::LEFT_TOP,
        file.kind.label(),
        FontId::proportional(12.5),
        color,
    );

    painter.text(
        pos2(when_left, top + 11.0),
        Align2::LEFT_TOP,
        relative_time(file.changed_ms, now_ms),
        FontId::proportional(12.5),
        TEXT,
    );
    painter.text(
        pos2(when_left, top + 31.0),
        Align2::LEFT_TOP,
        format_timestamp(file.changed_ms, "%b %d, %H:%M"),
        FontId::proportional(10.5),
        MUTED,
    );

    painter.text(
        pos2(size_right, top + 13.0),
        Align2::RIGHT_TOP,
        human_bytes(file.size),
        FontId::proportional(15.0),
        TEXT,
    );

    // Share of the total space held by all changed files.
    let bar_left = left;
    let bar_right = (size_left - 22.0).max(bar_left + 40.0);
    let bar_rect = Rect::from_min_max(pos2(bar_left, top + 52.0), pos2(bar_right, top + 55.0));
    painter.rect_filled(bar_rect, CornerRadius::same(2), TRACK);
    let share = if total_bytes > 0 {
        (file.size as f64 / total_bytes as f64).clamp(0.0, 1.0) as f32
    } else {
        0.0
    };
    let share_width = (bar_rect.width() * share).max(if share > 0.0 { 2.0 } else { 0.0 });
    if share_width > 0.0 {
        let share_rect =
            Rect::from_min_size(bar_rect.min, vec2(share_width.min(bar_rect.width()), bar_rect.height()));
        painter.rect_filled(share_rect, CornerRadius::same(2), color);
    }

    let action_response = ui.interact(
        action_rect,
        ui.make_persistent_id(("foldtrace-open", index, file.path.as_str())),
        Sense::click(),
    );
    let action_hovered = action_response.hovered();
    if action_hovered {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    painter.rect_filled(
        action_rect,
        CornerRadius::same(8),
        if action_hovered { ACCENT } else { Color32::from_rgb(22, 36, 54) },
    );
    painter.rect_stroke(
        action_rect,
        CornerRadius::same(8),
        Stroke::new(
            1.0_f32,
            if action_hovered {
                ACCENT
            } else {
                Color32::from_rgb(48, 68, 92)
            },
        ),
        StrokeKind::Inside,
    );
    painter.text(
        action_rect.center(),
        Align2::CENTER_CENTER,
        "Open",
        FontId::proportional(11.5),
        if action_hovered { ON_ACCENT } else { TEXT },
    );
    if action_response.clicked() {
        open_in_explorer(&file.path);
    }
}

fn empty_results_ui(ui: &mut Ui, result: &ScanResult) {
    ui.add_space(18.0);
    ui.vertical_centered(|ui| {
        let title = if result.gone_count > 0 {
            "No remaining changed files in this period"
        } else {
            "No file data changes found in this period"
        };
        let detail = if result.gone_count > 0 {
            format!(
                "{} files were deleted in this period. Open the Deleted tab to see them. Try a wider period to see other changes.",
                result.gone_count
            )
        } else if result.partial {
            "The journal is older than part of this period. Pick a later start time, or scan again after more activity."
                .to_string()
        } else {
            "Try a wider period, or choose another drive. FoldTrace lists only files that still exist and hold data."
                .to_string()
        };
        ui.label(RichText::new(title).size(15.0).strong().color(TEXT));
        ui.add_space(4.0);
        ui.add(
            egui::Label::new(RichText::new(detail).size(12.0).color(MUTED))
                .wrap()
                .halign(Align::Center),
        );
    });
}

fn paint_logo(ui: &mut Ui, size: f32) {
    let (rect, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    let painter = ui.painter_at(rect);
    let corner = CornerRadius::same((size * 0.27) as u8);
    painter.rect_filled(rect, corner, Color32::from_rgb(15, 40, 55));
    painter.rect_stroke(rect, corner, Stroke::new(1.0_f32, Color32::from_rgb(35, 75, 92)), StrokeKind::Inside);

    let left = rect.left();
    let top = rect.top();
    let bar_width = size * 0.115;
    let max_bottom = top + size * 0.76;
    let bars = [
        (0.22, 0.30, ACCENT),
        (0.43, 0.45, BLUE),
        (0.64, 0.58, AMBER),
    ];
    for (x_factor, h_factor, color) in bars {
        let x = left + size * x_factor;
        let height = size * h_factor;
        let bar = Rect::from_min_size(pos2(x, max_bottom - height), vec2(bar_width, height));
        painter.rect_filled(bar, CornerRadius::same(2), color);
    }
}

fn open_in_explorer(path: &str) {
    let _ = Command::new("explorer.exe")
        .raw_arg(format!("/select,\"{}\"", path))
        .spawn();
}

fn make_icon() -> egui::IconData {
    let size = 64usize;
    let mut rgba = vec![0u8; size * size * 4];
    for y in 0..size {
        for x in 0..size {
            let fx = x as f32 + 0.5;
            let fy = y as f32 + 0.5;
            let half = 32.0 - 14.0;
            let dx = (fx - 32.0).abs() - half;
            let dy = (fy - 32.0).abs() - half;
            let distance = (dx.max(0.0).powi(2) + dy.max(0.0).powi(2)).sqrt()
                + dx.max(dy).min(0.0)
                - 14.0;
            if distance > 0.3 {
                continue;
            }

            let t = (fy / 64.0).clamp(0.0, 1.0);
            let blend = |a: [u8; 3], b: [u8; 3]| -> [u8; 3] {
                [
                    (a[0] as f32 + (b[0] as f32 - a[0] as f32) * t) as u8,
                    (a[1] as f32 + (b[1] as f32 - a[1] as f32) * t) as u8,
                    (a[2] as f32 + (b[2] as f32 - a[2] as f32) * t) as u8,
                ]
            };
            let mut rgb = blend([20, 45, 67], [9, 17, 31]);

            let bars: [(f32, f32, f32, [u8; 3]); 3] = [
                (15.0, 23.0, 39.0, [45, 212, 191]),
                (27.0, 35.0, 30.0, [56, 189, 248]),
                (39.0, 47.0, 21.0, [251, 191, 36]),
            ];
            for (x0, x1, y0, color) in bars {
                if fx >= x0 && fx <= x1 && fy >= y0 && fy <= 50.0 {
                    rgb = color;
                }
            }

            let alpha = ((0.5 - distance).clamp(0.0, 1.0) * 255.0) as u8;
            let index = (y * size + x) * 4;
            rgba[index] = rgb[0];
            rgba[index + 1] = rgb[1];
            rgba[index + 2] = rgb[2];
            rgba[index + 3] = alpha;
        }
    }
    egui::IconData {
        rgba,
        width: size as u32,
        height: size as u32,
    }
}
