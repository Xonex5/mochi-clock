//! Chrono Mochi plugin: All-in-one Clock, Stopwatch, and Countdown Timer.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::LazyLock;
use std::time::Duration;

use jiff::Zoned;
use jiff::fmt::strtime;
use jiff::tz::TimeZone;
use tokio::time::Instant;

use mochi_sdk::{
    ActivitySpec, Area, BubbleId, BubbleSpec, CallError, ModuleCommand, ModuleCtx, ModuleEvent,
    Priority, Value, json,
};
use serde::{Deserialize, Serialize};

/// The longest timer: anything typed past it is refused, and adding time
/// stops there.
const MAX_DURATION: Duration = Duration::from_secs(99 * 3600);

/// `from + duration`, held to [`MAX_DURATION`] so it can't overflow.
fn deadline(from: Instant, duration: Duration) -> Instant {
    from.checked_add(duration.min(MAX_DURATION)).unwrap_or(from)
}

/// Milliseconds since the Unix epoch, `ahead` from now. Views count from
/// these with their own clock, so the plugin publishes only when
/// something changes, not every tenth of a second.
fn epoch_ms(ahead: Duration) -> u64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    u64::try_from((now + ahead).as_millis()).unwrap_or(u64::MAX)
}

/// How often world clocks read their zones' offsets again, for daylight
/// saving. Views move the time on themselves in between.
const ZONE_REFRESH: Duration = Duration::from_secs(60);

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Settings {
    default_timer_minutes: u64,
    clock_format: String,
    clock_24h: bool,
    area: Area,
    timer_bubble: bool,
    stopwatch_bubble: bool,
    sound: bool,
    alarm_volume: u32,
    sound_file: Option<String>,
    pause_media: bool,
    show_global_shortcuts: bool,
    global_key_pause: Option<String>,
    global_key_lap: Option<String>,
    global_key_reset: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            default_timer_minutes: 5,
            clock_format: "%H:%M:%S".to_string(),
            clock_24h: true,
            area: Area::CenterRight,
            timer_bubble: true,
            stopwatch_bubble: true,
            sound: true,
            alarm_volume: 80,
            sound_file: None,
            pause_media: true,
            show_global_shortcuts: false,
            global_key_pause: None,
            global_key_lap: None,
            global_key_reset: None,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
struct Lap {
    index: usize,
    split_ms: u64,
    total_ms: u64,
    formatted_split: String,
    formatted_total: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct StopwatchSession {
    index: usize,
    formatted_total: String,
    total_ms: u64,
    lap_count: usize,
    timestamp: String,
}

#[derive(Debug)]
struct Stopwatch {
    running: bool,
    paused: bool,
    start_instant: Option<Instant>,
    /// When it last started or resumed, for views: see [`epoch_ms`].
    since_ms: Option<u64>,
    accumulated: Duration,
    last_lap_total: Duration,
    laps: Vec<Lap>,
    history: Vec<StopwatchSession>,
    /// Runs saved so far, kept history or not: the next one's number.
    runs_saved: usize,
}

impl Stopwatch {
    fn new() -> Self {
        Self {
            running: false,
            paused: false,
            start_instant: None,
            since_ms: None,
            accumulated: Duration::ZERO,
            last_lap_total: Duration::ZERO,
            laps: Vec::new(),
            history: Vec::new(),
            runs_saved: 0,
        }
    }

    fn elapsed(&self) -> Duration {
        if self.running && !self.paused {
            self.accumulated + self.start_instant.map(|i| i.elapsed()).unwrap_or_default()
        } else {
            self.accumulated
        }
    }

    fn run_from_now(&mut self) {
        self.start_instant = Some(Instant::now());
        self.since_ms = Some(epoch_ms(Duration::ZERO));
    }

    fn start(&mut self) {
        if !self.running {
            self.running = true;
            self.paused = false;
            self.accumulated = Duration::ZERO;
            self.last_lap_total = Duration::ZERO;
            self.laps.clear();
            self.run_from_now();
        } else if self.paused {
            self.paused = false;
            self.run_from_now();
        }
    }

    fn pause(&mut self) {
        if self.running && !self.paused {
            if let Some(i) = self.start_instant.take() {
                self.accumulated += i.elapsed();
            }
            self.since_ms = None;
            self.paused = true;
        }
    }

    fn resume(&mut self) {
        if self.running && self.paused {
            self.paused = false;
            self.run_from_now();
        }
    }

    fn toggle_pause(&mut self) {
        if !self.running {
            self.start();
        } else if self.paused {
            self.resume();
        } else {
            self.pause();
        }
    }

    fn reset(&mut self, timestamp: &str) {
        let total = self.elapsed();
        if total.as_millis() > 0 {
            self.runs_saved += 1;
            self.history.insert(
                0,
                StopwatchSession {
                    index: self.runs_saved,
                    formatted_total: format_tenths(total),
                    total_ms: total.as_millis() as u64,
                    lap_count: self.laps.len(),
                    timestamp: timestamp.to_string(),
                },
            );
            if self.history.len() > 5 {
                self.history.truncate(5);
            }
        }
        self.running = false;
        self.paused = false;
        self.start_instant = None;
        self.since_ms = None;
        self.accumulated = Duration::ZERO;
        self.last_lap_total = Duration::ZERO;
        self.laps.clear();
    }

    fn lap(&mut self) {
        if self.running {
            let total = self.elapsed();
            let split = total.saturating_sub(self.last_lap_total);
            self.last_lap_total = total;
            let index = self.laps.len() + 1;
            self.laps.push(Lap {
                index,
                split_ms: split.as_millis() as u64,
                total_ms: total.as_millis() as u64,
                formatted_split: format_tenths(split),
                formatted_total: format_tenths(total),
            });
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum Countdown {
    /// Counting down to `target`; views count to `target_ms`, the same
    /// moment on the wall clock.
    Running {
        target: Instant,
        target_ms: u64,
    },
    Paused {
        left: Duration,
    },
}

impl Countdown {
    fn running(left: Duration) -> Self {
        Self::Running {
            target: deadline(Instant::now(), left),
            target_ms: epoch_ms(left.min(MAX_DURATION)),
        }
    }
}

#[derive(Debug, Clone)]
struct ActiveTimer {
    id: String,
    label: String,
    total: Duration,
    countdown: Countdown,
}

impl ActiveTimer {
    fn new(id: String, label: String, duration: Duration) -> Self {
        let total = duration.min(MAX_DURATION);
        Self {
            id,
            label,
            total,
            countdown: Countdown::running(total),
        }
    }

    fn paused(&self) -> bool {
        matches!(self.countdown, Countdown::Paused { .. })
    }

    fn left(&self, now: Instant) -> Duration {
        match self.countdown {
            Countdown::Running { target, .. } => target.saturating_duration_since(now),
            Countdown::Paused { left } => left,
        }
    }

    /// When it ends, while it runs.
    fn target(&self) -> Option<Instant> {
        match self.countdown {
            Countdown::Running { target, .. } => Some(target),
            Countdown::Paused { .. } => None,
        }
    }

    fn finished(&self, now: Instant) -> bool {
        self.target().is_some_and(|target| now >= target)
    }

    fn pause(&mut self) {
        if let Countdown::Running { target, .. } = self.countdown {
            self.countdown = Countdown::Paused {
                left: target.saturating_duration_since(Instant::now()),
            };
        }
    }

    fn resume(&mut self) {
        if let Countdown::Paused { left } = self.countdown {
            self.countdown = Countdown::running(left);
        }
    }

    fn toggle_pause(&mut self) {
        if self.paused() {
            self.resume();
        } else {
            self.pause();
        }
    }

    fn add(&mut self, extra: Duration) {
        // Held to the longest timer: what's left never goes past it.
        let extra = extra.min(MAX_DURATION.saturating_sub(self.left(Instant::now())));
        self.total = self.total.saturating_add(extra);
        self.countdown = match self.countdown {
            Countdown::Running { target, target_ms } => Countdown::Running {
                target: deadline(target, extra),
                target_ms: target_ms
                    .saturating_add(u64::try_from(extra.as_millis()).unwrap_or(u64::MAX)),
            },
            Countdown::Paused { left } => Countdown::Paused { left: left + extra },
        };
    }

    /// What views read: `target_ms` while it runs, `left_ms` while paused,
    /// so it stays the same until something changes.
    fn state(&self) -> Value {
        let (left_ms, target_ms) = match self.countdown {
            Countdown::Running { target_ms, .. } => (0, target_ms),
            Countdown::Paused { left } => (left.as_millis() as u64, 0),
        };
        json!({
            "id": self.id,
            "label": self.label,
            "paused": self.paused(),
            "total_ms": self.total.as_millis() as u64,
            "left_ms": left_ms,
            "target_ms": target_ms,
        })
    }
}

/// What the plugin keeps across mochid restarts, in the session directory.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    selected_cities: Option<Vec<String>>,
    alarm_volume: Option<u32>,
    history: Vec<StopwatchSession>,
    runs_saved: usize,
}

impl Saved {
    const FILE: &str = "state.json";

    /// What `dir` holds, or nothing saved when it holds nothing readable.
    fn load(dir: &Path) -> Self {
        match std::fs::read(dir.join(Self::FILE)) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|error| {
                report(&format!("ignoring the saved state: {error}"));
                Self::default()
            }),
            Err(_) => Self::default(),
        }
    }

    /// Writes a temporary file next to the saved one and renames it over,
    /// so a crash leaves the old state or the new one, never half.
    fn store(&self, dir: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(dir)?;
        let temporary = dir.join(format!("{}.tmp", Self::FILE));
        std::fs::write(&temporary, serde_json::to_vec(self)?)?;
        std::fs::rename(&temporary, dir.join(Self::FILE))
    }
}

/// mochid logs what a plugin prints on stderr.
#[allow(clippy::print_stderr)]
fn report(message: &str) {
    eprintln!("chrono: {message}");
}

struct ChronoPlugin {
    settings: Settings,
    mode: String,
    stopwatch: Stopwatch,
    timers: Vec<ActiveTimer>,
    next_timer_id: u64,
    alarm_volume: u32,
    media_playing: bool,
    active_bubble: Option<BubbleId>,
    selected_cities: Vec<String>,
    /// The timer last acted on: see [`ChronoPlugin::primary_timer`].
    focused_timer: Option<String>,
    /// What views last got: the same state isn't sent again.
    last_state: Option<Value>,
    last_bubble: Option<Value>,
    /// When world clocks read their zones' offsets again.
    refresh_at: Instant,
    /// Where [`Saved`] goes, and what was last written there.
    session_dir: PathBuf,
    last_saved: Saved,
}

impl ChronoPlugin {
    fn new(settings: Settings, session_dir: PathBuf) -> Self {
        let saved = Saved::load(&session_dir);
        let mut stopwatch = Stopwatch::new();
        stopwatch.history = saved.history.iter().take(5).cloned().collect();
        stopwatch.runs_saved = saved.runs_saved;
        let selected_cities = match &saved.selected_cities {
            Some(cities) => cities
                .iter()
                .filter(|id| WORLD_CITIES.iter().any(|city| city.id == id.as_str()))
                .cloned()
                .collect(),
            None => vec!["paris".into(), "tokyo".into(), "new_york".into()],
        };
        let alarm_volume = saved.alarm_volume.unwrap_or(settings.alarm_volume).min(100);
        Self {
            settings,
            mode: "timer".to_string(),
            stopwatch,
            timers: Vec::new(),
            next_timer_id: 0,
            alarm_volume,
            media_playing: false,
            active_bubble: None,
            selected_cities,
            focused_timer: None,
            last_state: None,
            last_bubble: None,
            refresh_at: Instant::now() + ZONE_REFRESH,
            session_dir,
            last_saved: saved,
        }
    }

    fn saved(&self) -> Saved {
        Saved {
            selected_cities: Some(self.selected_cities.clone()),
            alarm_volume: Some(self.alarm_volume),
            history: self.stopwatch.history.clone(),
            runs_saved: self.stopwatch.runs_saved,
        }
    }

    /// Writes what's kept across restarts when it changed since the last
    /// write.
    fn save(&mut self) {
        let saved = self.saved();
        if saved == self.last_saved {
            return;
        }
        match saved.store(&self.session_dir) {
            Ok(()) => self.last_saved = saved,
            Err(error) => report(&format!("cannot save the state: {error}")),
        }
    }

    /// The timer `id` names, or the active one without an id or with an
    /// empty one, which views send when they have none.
    fn timer_index(&self, id: Option<&str>) -> Result<usize, String> {
        match id.filter(|id| !id.is_empty()) {
            Some(id) => self
                .timers
                .iter()
                .position(|t| t.id == id)
                .ok_or_else(|| format!("no timer with id '{id}'")),
            None => self
                .primary_timer()
                .and_then(|primary| self.timers.iter().position(|t| t.id == primary.id))
                .ok_or_else(|| "no timer is running".to_string()),
        }
    }

    /// The timer the bubble and the card show, and actions without an id
    /// act on: the one last paused, resumed or extended while it lasts,
    /// else the running one that ends first, else the paused one with the
    /// least left. Pausing it keeps it here, so Resume finds it again.
    fn primary_timer(&self) -> Option<&ActiveTimer> {
        let now = Instant::now();
        self.focused_timer
            .as_deref()
            .and_then(|id| self.timers.iter().find(|t| t.id == id))
            .or_else(|| {
                self.timers
                    .iter()
                    .filter(|t| !t.paused())
                    .min_by_key(|t| t.left(now))
            })
            .or_else(|| self.timers.iter().min_by_key(|t| t.left(now)))
    }

    /// The next time the loop has work without an event: a timer ending,
    /// or world clocks reading their zones again. Both are fixed moments,
    /// so events in between don't push them back.
    fn next_wake(&self) -> Instant {
        self.timers
            .iter()
            .filter_map(ActiveTimer::target)
            .fold(self.refresh_at, Instant::min)
    }
}

fn main() -> ExitCode {
    mochi_sdk::run(run)
}

async fn run(mut ctx: ModuleCtx) -> Result<(), mochi_sdk::Error> {
    let settings: Settings = ctx.settings()?;
    let mut plugin = ChronoPlugin::new(settings, ctx.session_dir().to_owned());

    plugin.publish(&ctx);

    loop {
        let wake = plugin.next_wake();
        tokio::select! {
            event = ctx.next_event() => match event {
                None => return Ok(()),
                Some(ModuleEvent::Command(command)) => plugin.handle_command(&ctx, command),
                Some(ModuleEvent::BubbleClicked(_)) => plugin.handle_bubble_click(&ctx),
                Some(ModuleEvent::State { module, state }) if module == "media" => {
                    plugin.media_playing = state["status"] == "playing";
                }
                Some(_) => {}
            },
            _ = tokio::time::sleep_until(wake) => plugin.tick(&ctx),
        }
        plugin.save();
    }
}

impl ChronoPlugin {
    fn handle_command(&mut self, ctx: &ModuleCtx, command: ModuleCommand) {
        let action = command.action.clone();
        match action.as_str() {
            "status" => {
                let here = Zoned::now();
                let format = hour_format(&self.settings.clock_format, !self.settings.clock_24h);
                let time_str = strftime(&format, &here);
                let date_str = strftime(DATE_FORMAT, &here);
                let sw_desc = if self.stopwatch.running {
                    let state = if self.stopwatch.paused {
                        "paused"
                    } else {
                        "running"
                    };
                    format!(
                        "{} ({state}, {} laps)",
                        format_tenths(self.stopwatch.elapsed()),
                        self.stopwatch.laps.len()
                    )
                } else {
                    "idle".to_string()
                };
                let timer_desc = if !self.timers.is_empty() {
                    let details: Vec<String> = self
                        .timers
                        .iter()
                        .map(|t| {
                            let label = if t.label.is_empty() {
                                "Timer".to_string()
                            } else {
                                t.label.clone()
                            };
                            let state = if t.paused() { "paused" } else { "running" };
                            let left = format_timer(t.left(Instant::now()));
                            format!("{label}: {left} left ({state})")
                        })
                        .collect();
                    details.join("; ")
                } else {
                    "idle".to_string()
                };
                command.answer(Ok(format!(
                    "Clock: {time_str} ({date_str})\nStopwatch: {sw_desc}\nTimers: {timer_desc}\nAlarm volume: {}%\nActive mode: {}",
                    self.alarm_volume, self.mode
                )));
            }
            "mode" => {
                if let Some(new_mode) = command.args.str("mode") {
                    self.mode = new_mode.to_string();
                    self.publish(ctx);
                    command.reply(Ok(()));
                } else {
                    command.reply(Err("mode required (clock, stopwatch, timer)".into()));
                }
            }
            "timer_start" => {
                let input_str = command.args.str("duration").map(|s| s.to_string());
                let explicit_label = command
                    .args
                    .str("label")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);

                let (duration, parsed_label) = if let Some(ref s) = input_str {
                    match parse_duration_and_label(s) {
                        Some((d, l)) => (d, l),
                        None => {
                            command.reply(Err(format!(
                                "invalid duration '{s}': use e.g. 5m, 90s, 1h30, 10 min, 10:00 (99h at most)"
                            )));
                            return;
                        }
                    }
                } else {
                    (
                        Duration::from_secs(self.settings.default_timer_minutes.saturating_mul(60))
                            .min(MAX_DURATION),
                        None,
                    )
                };

                let final_label = explicit_label.or(parsed_label).unwrap_or_default();
                self.next_timer_id += 1;
                let id = format!("t{}", self.next_timer_id);
                let new_timer = ActiveTimer::new(id, final_label, duration);
                self.timers.push(new_timer);
                self.mode = "timer".to_string();
                self.sync_bubble(ctx);
                self.publish(ctx);
                command.reply(Ok(()));
            }
            "timer_pause" => match self.timer_index(command.args.str("id")) {
                Ok(index) => {
                    self.timers[index].toggle_pause();
                    self.focused_timer = Some(self.timers[index].id.clone());
                    self.sync_bubble(ctx);
                    self.publish(ctx);
                    command.reply(Ok(()));
                }
                Err(error) => command.reply(Err(error)),
            },
            "timer_stop" => match self.timer_index(command.args.str("id")) {
                Ok(index) => {
                    self.timers.remove(index);
                    self.sync_bubble(ctx);
                    self.publish(ctx);
                    command.reply(Ok(()));
                }
                Err(error) => command.reply(Err(error)),
            },
            "timer_stop_all" => {
                self.timers.clear();
                self.sync_bubble(ctx);
                self.publish(ctx);
                command.reply(Ok(()));
            }
            "timer_add" => {
                let Some(s) = command.args.str("duration") else {
                    command.reply(Err("duration argument required".into()));
                    return;
                };
                let Some(extra) = parse_duration(s) else {
                    let error =
                        format!("invalid duration '{s}': use e.g. 1m, 30s, 1h30 (99h at most)");
                    command.reply(Err(error));
                    return;
                };
                match self.timer_index(command.args.str("id")) {
                    Ok(index) => {
                        self.timers[index].add(extra);
                        self.focused_timer = Some(self.timers[index].id.clone());
                        self.sync_bubble(ctx);
                        self.publish(ctx);
                        command.reply(Ok(()));
                    }
                    Err(error) => command.reply(Err(error)),
                }
            }
            "timer_volume" => {
                if let Some(vol) = command.args.int("volume") {
                    self.alarm_volume = vol.clamp(0, 100) as u32;
                    self.publish(ctx);
                    command.reply(Ok(()));
                } else {
                    command.reply(Err("volume required (0 to 100)".into()));
                }
            }
            "timer_test_sound" => {
                play_alarm(self.settings.sound_file.as_deref(), self.alarm_volume);
                command.reply(Ok(()));
            }
            "stopwatch_start" => {
                self.mode = "stopwatch".to_string();
                self.stopwatch.start();
                self.sync_bubble(ctx);
                self.publish(ctx);
                command.reply(Ok(()));
            }
            "stopwatch_pause" => {
                self.stopwatch.toggle_pause();
                self.sync_bubble(ctx);
                self.publish(ctx);
                command.reply(Ok(()));
            }
            "stopwatch_reset" => {
                let time_str = strftime("%H:%M:%S", &Zoned::now());
                self.stopwatch.reset(&time_str);
                self.sync_bubble(ctx);
                self.publish(ctx);
                command.reply(Ok(()));
            }
            "stopwatch_lap" => {
                if self.stopwatch.running {
                    self.stopwatch.lap();
                    self.publish(ctx);
                    command.reply(Ok(()));
                } else {
                    command.reply(Err("stopwatch is not running".into()));
                }
            }
            "stopwatch_export" => {
                let mut text = String::new();
                if !self.stopwatch.laps.is_empty() {
                    text.push_str("Stopwatch Laps:\n");
                    for lap in &self.stopwatch.laps {
                        text.push_str(&format!(
                            "Lap {}: +{} ({})\n",
                            lap.index, lap.formatted_split, lap.formatted_total
                        ));
                    }
                    text.push_str(&format!(
                        "Total: {}\n",
                        format_tenths(self.stopwatch.elapsed())
                    ));
                } else if !self.stopwatch.history.is_empty() {
                    text.push_str("Stopwatch History:\n");
                    for run in &self.stopwatch.history {
                        text.push_str(&format!(
                            "Run #{}: {} ({} laps) - {}\n",
                            run.index, run.formatted_total, run.lap_count, run.timestamp
                        ));
                    }
                } else {
                    text.push_str(&format!(
                        "Stopwatch: {}\n",
                        format_tenths(self.stopwatch.elapsed())
                    ));
                }

                copy_text(ctx, text, command);
            }
            "stopwatch_clear_history" => {
                self.stopwatch.history.clear();
                // A cleared history counts from run #1 again.
                self.stopwatch.runs_saved = 0;
                self.publish(ctx);
                command.reply(Ok(()));
            }
            "copy" => match command.args.str("text").filter(|text| !text.is_empty()) {
                Some(text) => {
                    let text = text.to_string();
                    copy_text(ctx, text, command);
                }
                None => command.reply(Err("text required".into())),
            },
            "launcher_search" => {
                let query = command.args.str("query").unwrap_or("").trim();
                let mut results = Vec::new();

                if query.is_empty() {
                    results.push(json!({
                        "title": "Start 5 min timer",
                        "subtitle": ":t 5m",
                        "icon": "bell",
                        "id": "start:5m"
                    }));
                    results.push(json!({
                        "title": "Start 25 min timer",
                        "subtitle": ":t 25m",
                        "icon": "bell",
                        "id": "start:25m"
                    }));
                    results.push(json!({
                        "title": "Stopwatch: Start / Pause",
                        "subtitle": ":t sw",
                        "icon": "bolt",
                        "id": "sw_toggle"
                    }));
                    if !self.timers.is_empty() {
                        results.push(json!({
                            "title": "Stop all active timers",
                            "subtitle": format!("{} timers active", self.timers.len()),
                            "icon": "stop",
                            "id": "timer_stop_all"
                        }));
                    }
                } else if query.eq_ignore_ascii_case("sw")
                    || query.eq_ignore_ascii_case("stopwatch")
                {
                    results.push(json!({
                        "title": if self.stopwatch.running { "Pause stopwatch" } else { "Start stopwatch" },
                        "subtitle": format_tenths(self.stopwatch.elapsed()),
                        "icon": "bolt",
                        "id": "sw_toggle"
                    }));
                    if self.stopwatch.running {
                        results.push(json!({
                            "title": "Record lap",
                            "subtitle": format!("{} laps", self.stopwatch.laps.len()),
                            "icon": "plus",
                            "id": "sw_lap"
                        }));
                        results.push(json!({
                            "title": "Reset stopwatch",
                            "subtitle": "Stop and clear laps",
                            "icon": "stop",
                            "id": "sw_reset"
                        }));
                    }
                } else if let Some((dur, label)) = parse_duration_and_label(query) {
                    let dur_text = format_timer(dur);
                    let title = if let Some(ref l) = label {
                        format!("Start timer: {dur_text} ({l})")
                    } else {
                        format!("Start timer: {dur_text}")
                    };
                    results.push(json!({
                        "title": title,
                        "subtitle": format!("Timer duration: {dur_text}"),
                        "icon": "bell",
                        "id": format!("start:{query}")
                    }));
                } else {
                    results.push(json!({
                        "title": format!("Start timer: {query}"),
                        "subtitle": "Type duration (e.g. 10m, 90s, 1h 30m)",
                        "icon": "bell",
                        "id": format!("start:{query}")
                    }));
                }

                let output_lines: Vec<String> =
                    results.into_iter().map(|r| r.to_string()).collect();
                command.answer(Ok(output_lines.join("\n")));
            }
            "launcher_pick" => {
                let id = command.args.str("id").unwrap_or("").to_string();
                if id == "sw_toggle" {
                    self.stopwatch.toggle_pause();
                } else if id == "sw_lap" {
                    self.stopwatch.lap();
                } else if id == "sw_reset" {
                    let time_str = strftime("%H:%M:%S", &Zoned::now());
                    self.stopwatch.reset(&time_str);
                } else if id == "timer_stop_all" {
                    self.timers.clear();
                } else if let Some(rest) = id.strip_prefix("start:")
                    && let Some((dur, label)) = parse_duration_and_label(rest)
                {
                    self.next_timer_id += 1;
                    let tid = format!("t{}", self.next_timer_id);
                    let timer = ActiveTimer::new(tid, label.unwrap_or_default(), dur);
                    self.timers.push(timer);
                    self.mode = "timer".to_string();
                }
                self.sync_bubble(ctx);
                self.publish(ctx);
                command.reply(Ok(()));
            }
            "clock_add_city" => {
                let city_opt = command.args.str("city");
                if let Some(c) = city_opt {
                    if !WORLD_CITIES.iter().any(|city| city.id == c) {
                        let error = format!("unknown city '{c}'");
                        command.reply(Err(error));
                        return;
                    }
                    if !self.selected_cities.iter().any(|x| x == c) {
                        self.selected_cities.push(c.to_string());
                    }
                    self.publish(ctx);
                    command.reply(Ok(()));
                } else {
                    command.reply(Err("city argument required".into()));
                }
            }
            "clock_remove_city" => {
                let city_opt = command.args.str("city");
                if let Some(c) = city_opt {
                    self.selected_cities.retain(|x| x != c);
                    self.publish(ctx);
                    command.reply(Ok(()));
                } else {
                    command.reply(Err("city argument required".into()));
                }
            }
            other => command.reply(Err(format!("unknown action: {other}"))),
        }
    }

    fn handle_bubble_click(&mut self, ctx: &ModuleCtx) {
        if let Ok(index) = self.timer_index(None) {
            self.timers[index].toggle_pause();
            self.focused_timer = Some(self.timers[index].id.clone());
        } else if self.stopwatch.running || self.stopwatch.paused {
            self.stopwatch.toggle_pause();
        }
        self.sync_bubble(ctx);
        self.publish(ctx);
    }

    fn tick(&mut self, ctx: &ModuleCtx) {
        let now = Instant::now();
        let (finished, left): (Vec<_>, Vec<_>) = std::mem::take(&mut self.timers)
            .into_iter()
            .partition(|timer| timer.finished(now));
        self.timers = left;

        for timer in &finished {
            self.announce_finished(ctx, timer);
        }
        if !finished.is_empty() {
            self.sync_bubble(ctx);
        }
        if now >= self.refresh_at {
            self.refresh_at = now + ZONE_REFRESH;
        }
        self.publish(ctx);
    }

    fn announce_finished(&self, ctx: &ModuleCtx, timer: &ActiveTimer) {
        let label = &timer.label;
        let total_secs = timer.total.as_secs_f64().round() as u64;
        let total_mins = total_secs / 60;
        let rem_secs = total_secs % 60;
        let dur_text = if total_mins > 0 && rem_secs > 0 {
            format!("{total_mins} min {rem_secs} s")
        } else if total_mins > 0 {
            format!("{total_mins} min")
        } else {
            format!("{total_secs} sec")
        };
        let dur_arg = if total_mins > 0 && rem_secs > 0 {
            format!("{total_mins}m {rem_secs}s")
        } else if total_mins > 0 {
            format!("{total_mins}m")
        } else {
            format!("{total_secs}s")
        };
        let title = if label.is_empty() {
            "Timer finished!".to_string()
        } else {
            format!("Timer '{label}' finished!")
        };

        ctx.present(
            ActivitySpec::new("Done")
                .expanded("Expanded")
                .priority(Priority::HIGH)
                .timeout(Duration::from_secs(8))
                .payload(json!({
                    "title": title,
                    "duration": dur_text,
                    "duration_arg": dur_arg,
                    "label": label,
                })),
        );

        if self.settings.sound {
            play_alarm(self.settings.sound_file.as_deref(), self.alarm_volume);
        }

        if self.settings.pause_media && self.media_playing {
            let call = ctx.call("media", "pause", &[]);
            tokio::spawn(async move {
                let _ = call.await;
            });
        }
    }

    /// The payload the bubble shows: the active timer, or the stopwatch
    /// while it runs or is paused, or `None` for no bubble.
    fn bubble_payload(&self) -> Option<Value> {
        if self.settings.timer_bubble
            && let Some(timer) = self.primary_timer()
        {
            let mut payload = timer.state();
            payload["kind"] = json!("timer");
            payload["count"] = json!(self.timers.len());
            return Some(payload);
        }
        if self.settings.stopwatch_bubble && self.stopwatch.running {
            return Some(json!({
                "kind": "stopwatch",
                "paused": self.stopwatch.paused,
                "since_ms": self.stopwatch.since_ms,
                "banked_ms": self.stopwatch.accumulated.as_millis() as u64,
                "laps": self.stopwatch.laps.len(),
            }));
        }
        None
    }

    fn sync_bubble(&mut self, ctx: &ModuleCtx) {
        let Some(payload) = self.bubble_payload() else {
            if let Some(id) = self.active_bubble.take() {
                ctx.hide_bubble(id);
            }
            self.last_bubble = None;
            return;
        };
        if let Some(id) = self.active_bubble {
            if self.last_bubble.as_ref() != Some(&payload) {
                ctx.update_bubble(id, payload.clone());
            }
        } else {
            let id = ctx.show_bubble(
                BubbleSpec::new("Bubble")
                    .wide("Expanded")
                    .key("chrono")
                    .area(self.settings.area)
                    .priority(Priority::LOW)
                    .payload(payload.clone())
                    .news(),
            );
            self.active_bubble = Some(id);
        }
        self.last_bubble = Some(payload);
    }

    /// Publishes the state, unless views already have the same. It holds
    /// moments, not running counts, so it changes only when something
    /// happens.
    fn publish(&mut self, ctx: &ModuleCtx) {
        let state = self.state();
        if self.last_state.as_ref() == Some(&state) {
            return;
        }
        ctx.publish_state(state.clone());
        self.last_state = Some(state);
    }

    fn state(&self) -> Value {
        let timers: Vec<Value> = self.timers.iter().map(ActiveTimer::state).collect();
        let mut timer_state = match self.primary_timer() {
            Some(primary) => {
                let mut state = primary.state();
                state["running"] = json!(true);
                state
            }
            None => json!({ "running": false, "paused": false, "label": "" }),
        };
        timer_state["count"] = json!(self.timers.len());
        timer_state["active_timers"] = json!(timers);
        timer_state["default_minutes"] = json!(self.settings.default_timer_minutes);
        timer_state["volume"] = json!(self.alarm_volume);

        json!({
            "mode": self.mode,
            "clock": {
                "twelve_hour": !self.settings.clock_24h,
                "format_12h": hour_format(&self.settings.clock_format, true),
                "format_24h": hour_format(&self.settings.clock_format, false),
                "world_clocks": world_clocks(&self.selected_cities, &Zoned::now()),
                "available_cities": city_catalog(),
                "selected_cities": self.selected_cities,
            },
            "stopwatch": {
                "running": self.stopwatch.running,
                "paused": self.stopwatch.paused,
                "since_ms": self.stopwatch.since_ms,
                "banked_ms": self.stopwatch.accumulated.as_millis() as u64,
                "laps": self.stopwatch.laps,
                "lap_count": self.stopwatch.laps.len(),
                "last_lap": self.stopwatch.laps.last(),
                "history": self.stopwatch.history,
                "show_global_shortcuts": self.settings.show_global_shortcuts,
                "global_key_pause": self.settings.global_key_pause.as_deref().unwrap_or("Super+K"),
                "global_key_lap": self.settings.global_key_lap.as_deref().unwrap_or("Super+Shift+K"),
                "global_key_reset": self.settings.global_key_reset.as_deref().unwrap_or("Super+Ctrl+R"),
            },
            "timer": timer_state,
        })
    }
}

/// `zoned` as `format`, strftime-style, falling back to `%H:%M:%S` when
/// the format has something jiff can't write.
fn strftime(format: &str, zoned: &Zoned) -> String {
    strtime::format(format, zoned)
        .or_else(|_| strtime::format("%H:%M:%S", zoned))
        .unwrap_or_default()
}

/// `format`, a clock_format, with 12-hour hours and AM/PM when `twelve`,
/// or 24-hour hours without: the 12h/24h switch keeps the rest, like
/// whether seconds show.
fn hour_format(format: &str, twelve: bool) -> String {
    let is_twelve = ["%I", "%-I", "%l", "%p", "%P"]
        .iter()
        .any(|field| format.contains(field));
    if twelve == is_twelve {
        return format.to_string();
    }
    if twelve {
        // Unpadded, as 12-hour clocks write it: 9:05, not 09:05.
        let hours = format
            .replace("%-H", "%-I")
            .replace("%H", "%-I")
            .replace("%k", "%l");
        format!("{hours} %p")
    } else {
        format
            .replace(" %p", "")
            .replace(" %P", "")
            .replace("%p", "")
            .replace("%P", "")
            .replace("%-I", "%-H")
            .replace("%I", "%H")
            .replace("%l", "%k")
            .trim_end()
            .to_string()
    }
}

/// The day as the clock writes it, like `Thursday, December 17, 2026`.
const DATE_FORMAT: &str = "%A, %B %-d, %Y";

struct CityDef {
    id: &'static str,
    city: &'static str,
    country: &'static str,
    timezone: &'static str,
}

#[rustfmt::skip]
const WORLD_CITIES: &[CityDef] = &[
    // Americas
    CityDef { id: "new_york", city: "New York", country: "United States", timezone: "America/New_York" },
    CityDef { id: "los_angeles", city: "Los Angeles", country: "United States", timezone: "America/Los_Angeles" },
    CityDef { id: "chicago", city: "Chicago", country: "United States", timezone: "America/Chicago" },
    CityDef { id: "san_francisco", city: "San Francisco", country: "United States", timezone: "America/Los_Angeles" },
    CityDef { id: "toronto", city: "Toronto", country: "Canada", timezone: "America/Toronto" },
    CityDef { id: "vancouver", city: "Vancouver", country: "Canada", timezone: "America/Vancouver" },
    CityDef { id: "montreal", city: "Montreal", country: "Canada", timezone: "America/Toronto" },
    CityDef { id: "mexico_city", city: "Mexico City", country: "Mexico", timezone: "America/Mexico_City" },
    CityDef { id: "sao_paulo", city: "São Paulo", country: "Brazil", timezone: "America/Sao_Paulo" },
    CityDef { id: "buenos_aires", city: "Buenos Aires", country: "Argentina", timezone: "America/Argentina/Buenos_Aires" },
    CityDef { id: "santiago", city: "Santiago", country: "Chile", timezone: "America/Santiago" },
    CityDef { id: "bogota", city: "Bogotá", country: "Colombia", timezone: "America/Bogota" },
    CityDef { id: "lima", city: "Lima", country: "Peru", timezone: "America/Lima" },

    // Europe
    CityDef { id: "london", city: "London", country: "United Kingdom", timezone: "Europe/London" },
    CityDef { id: "paris", city: "Paris", country: "France", timezone: "Europe/Paris" },
    CityDef { id: "berlin", city: "Berlin", country: "Germany", timezone: "Europe/Berlin" },
    CityDef { id: "rome", city: "Rome", country: "Italy", timezone: "Europe/Rome" },
    CityDef { id: "madrid", city: "Madrid", country: "Spain", timezone: "Europe/Madrid" },
    CityDef { id: "amsterdam", city: "Amsterdam", country: "Netherlands", timezone: "Europe/Amsterdam" },
    CityDef { id: "brussels", city: "Brussels", country: "Belgium", timezone: "Europe/Brussels" },
    CityDef { id: "zurich", city: "Zurich", country: "Switzerland", timezone: "Europe/Zurich" },
    CityDef { id: "vienna", city: "Vienna", country: "Austria", timezone: "Europe/Vienna" },
    CityDef { id: "stockholm", city: "Stockholm", country: "Sweden", timezone: "Europe/Stockholm" },
    CityDef { id: "oslo", city: "Oslo", country: "Norway", timezone: "Europe/Oslo" },
    CityDef { id: "copenhagen", city: "Copenhagen", country: "Denmark", timezone: "Europe/Copenhagen" },
    CityDef { id: "helsinki", city: "Helsinki", country: "Finland", timezone: "Europe/Helsinki" },
    CityDef { id: "warsaw", city: "Warsaw", country: "Poland", timezone: "Europe/Warsaw" },
    CityDef { id: "prague", city: "Prague", country: "Czech Republic", timezone: "Europe/Prague" },
    CityDef { id: "athens", city: "Athens", country: "Greece", timezone: "Europe/Athens" },
    CityDef { id: "dublin", city: "Dublin", country: "Ireland", timezone: "Europe/Dublin" },
    CityDef { id: "lisbon", city: "Lisbon", country: "Portugal", timezone: "Europe/Lisbon" },
    CityDef { id: "istanbul", city: "Istanbul", country: "Turkey", timezone: "Europe/Istanbul" },
    CityDef { id: "kyiv", city: "Kyiv", country: "Ukraine", timezone: "Europe/Kyiv" },
    CityDef { id: "moscow", city: "Moscow", country: "Russia", timezone: "Europe/Moscow" },

    // Asia & Middle East
    CityDef { id: "tokyo", city: "Tokyo", country: "Japan", timezone: "Asia/Tokyo" },
    CityDef { id: "seoul", city: "Seoul", country: "South Korea", timezone: "Asia/Seoul" },
    CityDef { id: "beijing", city: "Beijing", country: "China", timezone: "Asia/Shanghai" },
    CityDef { id: "hong_kong", city: "Hong Kong", country: "Hong Kong", timezone: "Asia/Hong_Kong" },
    CityDef { id: "taipei", city: "Taipei", country: "Taiwan", timezone: "Asia/Taipei" },
    CityDef { id: "singapore", city: "Singapore", country: "Singapore", timezone: "Asia/Singapore" },
    CityDef { id: "bangkok", city: "Bangkok", country: "Thailand", timezone: "Asia/Bangkok" },
    CityDef { id: "hanoi", city: "Hanoi", country: "Vietnam", timezone: "Asia/Bangkok" },
    CityDef { id: "jakarta", city: "Jakarta", country: "Indonesia", timezone: "Asia/Jakarta" },
    CityDef { id: "kuala_lumpur", city: "Kuala Lumpur", country: "Malaysia", timezone: "Asia/Kuala_Lumpur" },
    CityDef { id: "manila", city: "Manila", country: "Philippines", timezone: "Asia/Manila" },
    CityDef { id: "mumbai", city: "Mumbai", country: "India", timezone: "Asia/Kolkata" },
    CityDef { id: "dubai", city: "Dubai", country: "United Arab Emirates", timezone: "Asia/Dubai" },
    CityDef { id: "doha", city: "Doha", country: "Qatar", timezone: "Asia/Qatar" },
    CityDef { id: "riyadh", city: "Riyadh", country: "Saudi Arabia", timezone: "Asia/Riyadh" },
    CityDef { id: "jerusalem", city: "Jerusalem", country: "Israel", timezone: "Asia/Jerusalem" },

    // Africa
    CityDef { id: "cairo", city: "Cairo", country: "Egypt", timezone: "Africa/Cairo" },
    CityDef { id: "johannesburg", city: "Johannesburg", country: "South Africa", timezone: "Africa/Johannesburg" },
    CityDef { id: "casablanca", city: "Casablanca", country: "Morocco", timezone: "Africa/Casablanca" },
    CityDef { id: "nairobi", city: "Nairobi", country: "Kenya", timezone: "Africa/Nairobi" },
    CityDef { id: "lagos", city: "Lagos", country: "Nigeria", timezone: "Africa/Lagos" },

    // Oceania & Pacific
    CityDef { id: "sydney", city: "Sydney", country: "Australia", timezone: "Australia/Sydney" },
    CityDef { id: "melbourne", city: "Melbourne", country: "Australia", timezone: "Australia/Melbourne" },
    CityDef { id: "brisbane", city: "Brisbane", country: "Australia", timezone: "Australia/Brisbane" },
    CityDef { id: "perth", city: "Perth", country: "Australia", timezone: "Australia/Perth" },
    CityDef { id: "auckland", city: "Auckland", country: "New Zealand", timezone: "Pacific/Auckland" },
    CityDef { id: "honolulu", city: "Honolulu", country: "United States (Hawaii)", timezone: "Pacific/Honolulu" },
];

/// Every city the picker offers, the same every time: built once.
fn city_catalog() -> &'static Value {
    static CATALOG: LazyLock<Value> = LazyLock::new(|| {
        WORLD_CITIES
            .iter()
            .map(|city| {
                json!({
                    "id": city.id,
                    "city": city.city,
                    "country": city.country,
                    "timezone": city.timezone,
                })
            })
            .collect()
    });
    &CATALOG
}

/// Each of the `selected` cities, by id, with its zone's offset from UTC
/// now and how far it is from `here`. Views move UTC by the offset to show
/// its time. Reads the zones with jiff, which caches them: nothing touches
/// `TZ`. A city whose zone the system lacks is left out.
fn world_clocks(selected: &[String], here: &Zoned) -> HashMap<String, Value> {
    let now = here.timestamp();
    selected
        .iter()
        .filter_map(|id| {
            let city = WORLD_CITIES.iter().find(|city| city.id == id)?;
            let zone = TimeZone::get(city.timezone).ok()?;
            let offset = zone.to_offset(now).seconds();
            Some((
                city.id.to_string(),
                json!({
                    "id": city.id,
                    "city": city.city,
                    "country": city.country,
                    "timezone": city.timezone,
                    "utc_offset": offset,
                    "offset": format_offset(offset - here.offset().seconds()),
                }),
            ))
        })
        .collect()
}

/// How far a zone is ahead of here, like `+8h`, `+4h30` or `-5h45`.
fn format_offset(diff_secs: i32) -> String {
    if diff_secs == 0 {
        return "Same time".to_string();
    }
    let sign = if diff_secs > 0 { '+' } else { '-' };
    let minutes = diff_secs.unsigned_abs() / 60;
    match (minutes / 60, minutes % 60) {
        (hours, 0) => format!("{sign}{hours}h"),
        (hours, rest) => format!("{sign}{hours}h{rest:02}"),
    }
}

fn format_tenths(d: Duration) -> String {
    let total_millis = d.as_millis();
    let total_secs = total_millis / 1000;
    let tenths = (total_millis % 1000) / 100;
    let hours = total_secs / 3600;
    let mins = (total_secs % 3600) / 60;
    let secs = total_secs % 60;
    if hours > 0 {
        format!("{hours:02}:{mins:02}:{secs:02}.{tenths}")
    } else {
        format!("{mins:02}:{secs:02}.{tenths}")
    }
}

fn format_timer(d: Duration) -> String {
    let total_secs = d.as_secs_f64().ceil() as u64;
    let hours = total_secs / 3600;
    let mins = (total_secs % 3600) / 60;
    let secs = total_secs % 60;
    if hours > 0 {
        format!("{hours:02}:{mins:02}:{secs:02}")
    } else {
        format!("{mins:02}:{secs:02}")
    }
}

/// Seconds in a unit as people type it: `h`, `hr`, `hours`, `m`, `min`,
/// `minutes`, `s`, `sec`, `seconds`, any case.
fn unit_secs(unit: &str) -> Option<f64> {
    match unit.to_ascii_lowercase().as_str() {
        "h" | "hr" | "hrs" | "hour" | "hours" => Some(3600.0),
        "m" | "min" | "mins" | "minute" | "minutes" => Some(60.0),
        "s" | "sec" | "secs" | "second" | "seconds" => Some(1.0),
        _ => None,
    }
}

/// The unit a bare number after `unit` counts in: minutes after hours, as
/// in `1h30`, seconds after minutes.
fn next_unit(unit: f64) -> f64 {
    if unit >= 3600.0 { 60.0 } else { 1.0 }
}

/// One piece of a duration token: a number, a unit, or both, as in `5`,
/// `min` and `5min`.
#[derive(Debug, PartialEq)]
struct Piece {
    number: Option<f64>,
    unit: Option<f64>,
}

/// Splits a token like `1h30m`, `1h30`, `5min`, `10` or `min` into pieces,
/// or `None` when it isn't part of a duration, like `Tea`.
fn pieces(token: &str) -> Option<Vec<Piece>> {
    let mut pieces = Vec::new();
    let mut rest = token;
    while !rest.is_empty() {
        let digits = rest
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .unwrap_or(rest.len());
        let number = if digits > 0 {
            let number: f64 = rest[..digits].parse().ok()?;
            Some(number)
        } else {
            None
        };
        rest = &rest[digits..];
        let letters = rest
            .find(|c: char| !c.is_ascii_alphabetic())
            .unwrap_or(rest.len());
        let unit = if letters > 0 {
            Some(unit_secs(&rest[..letters])?)
        } else {
            None
        };
        rest = &rest[letters..];
        if number.is_none() && unit.is_none() {
            // Neither a digit nor a letter: `5m!` isn't a duration.
            return None;
        }
        pieces.push(Piece { number, unit });
    }
    Some(pieces)
}

/// `h:mm:ss` or `m:ss`, like `1:30:00` or `05:00`.
fn parse_clock(token: &str) -> Option<Duration> {
    let parts: Vec<u64> = token
        .split(':')
        .map(|part| part.parse().ok())
        .collect::<Option<_>>()?;
    let total = match parts[..] {
        [m, s] => m.checked_mul(60)?.checked_add(s)?,
        [h, m, s] => h
            .checked_mul(3600)?
            .checked_add(m.checked_mul(60)?)?
            .checked_add(s)?,
        _ => return None,
    };
    capped_secs(total)
}

/// Reads a timer as people type it: a duration, then an optional label.
/// The duration is `h:mm:ss` or `m:ss`, or numbers with units, spaced or
/// not (`1h 30m`, `1h30m`, `1h30`, `5min`, `90sec`, `10 min`, `1.5h`); a
/// number without a unit counts in minutes, or in the unit after the one
/// before it. Words that aren't units start the label: `10 min Tea` is ten
/// minutes labelled `Tea`. `None` without a duration, for zero, or past
/// [`MAX_DURATION`].
fn parse_duration_and_label(input: &str) -> Option<(Duration, Option<String>)> {
    let tokens: Vec<&str> = input.split_whitespace().collect();
    let first = *tokens.first()?;
    let label = |from: usize| {
        let label = tokens[from..].join(" ");
        (!label.is_empty()).then_some(label)
    };

    if first.contains(':') {
        let duration = parse_clock(first)?;
        return (!duration.is_zero()).then(|| (duration, label(1)));
    }

    let mut secs = 0.0;
    // A number still waiting for its unit, like `10` in `10 min`.
    let mut pending: Option<f64> = None;
    let mut last_unit: Option<f64> = None;
    let mut used = 0;

    'tokens: for token in &tokens {
        let Some(pieces) = pieces(token) else {
            break;
        };
        // A bare unit needs a number before it; a second bare number
        // can't follow the first.
        let fits = |piece: &Piece, pending: Option<f64>| match piece {
            Piece {
                number: None,
                unit: Some(_),
            } => pending.is_some(),
            Piece {
                number: Some(_),
                unit: None,
            } => pending.is_none(),
            _ => true,
        };
        let mut waiting = pending;
        for piece in &pieces {
            if !fits(piece, waiting) {
                break 'tokens;
            }
            waiting = match piece {
                Piece {
                    number: Some(n),
                    unit: None,
                } => Some(*n),
                _ => None,
            };
        }
        for piece in pieces {
            match piece {
                Piece {
                    number: Some(n),
                    unit: Some(unit),
                } => {
                    if let Some(bare) = pending.take() {
                        secs += bare * last_unit.map_or(60.0, next_unit);
                    }
                    secs += n * unit;
                    last_unit = Some(unit);
                }
                Piece {
                    number: Some(n),
                    unit: None,
                } => pending = Some(n),
                Piece {
                    number: None,
                    unit: Some(unit),
                } => {
                    secs += pending.take().unwrap_or_default() * unit;
                    last_unit = Some(unit);
                }
                Piece {
                    number: None,
                    unit: None,
                } => unreachable!("pieces never makes one"),
            }
        }
        used += 1;
    }

    if used == 0 {
        return None;
    }
    if let Some(bare) = pending {
        secs += bare * last_unit.map_or(60.0, next_unit);
    }
    let duration = capped_secs_f64(secs)?;
    (!duration.is_zero()).then(|| (duration, label(used)))
}

/// A duration alone, like `timer_add` takes: no label after it.
fn parse_duration(input: &str) -> Option<Duration> {
    match parse_duration_and_label(input)? {
        (duration, None) => Some(duration),
        (_, Some(_)) => None,
    }
}

/// `secs` as a duration, or `None` past [`MAX_DURATION`].
fn capped_secs(secs: u64) -> Option<Duration> {
    let duration = Duration::from_secs(secs);
    (duration <= MAX_DURATION).then_some(duration)
}

/// Like [`capped_secs`], and `None` for infinity or NaN too.
fn capped_secs_f64(secs: f64) -> Option<Duration> {
    let duration = Duration::try_from_secs_f64(secs).ok()?;
    (duration <= MAX_DURATION).then_some(duration)
}

/// Copies `text` through the clipboard module, so its history has it, or
/// with wl-copy when that module isn't enabled, then answers `command`
/// with how it went. Runs on its own task: a slow clipboard doesn't hold
/// up the plugin.
fn copy_text(ctx: &ModuleCtx, text: String, command: ModuleCommand) {
    let call = ctx.call("clipboard", "copy-text", &[&text]);
    tokio::spawn(async move {
        let result = match call.await {
            Ok(()) => Ok(()),
            Err(CallError::NotEnabled(_)) => wl_copy(&text).await,
            Err(error) => Err(format!("the clipboard module couldn't copy: {error}")),
        };
        command.reply(result);
    });
}

/// Hands `text` to wl-copy, which keeps serving it once this returns.
async fn wl_copy(text: &str) -> Result<(), String> {
    use std::process::Stdio;
    use tokio::io::AsyncWriteExt;

    let mut child = tokio::process::Command::new("wl-copy")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| {
            format!("can't copy: enable the clipboard module or install wl-copy ({error})")
        })?;
    let mut stdin = child.stdin.take().ok_or("wl-copy has no stdin")?;
    stdin
        .write_all(text.as_bytes())
        .await
        .map_err(|error| format!("wl-copy didn't take the text: {error}"))?;
    drop(stdin);
    let status = child
        .wait()
        .await
        .map_err(|error| format!("wl-copy: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("wl-copy failed ({status})"))
    }
}

fn play_alarm(custom_sound: Option<&str>, volume: u32) {
    if volume == 0 {
        return;
    }
    let default_sound = "/usr/share/sounds/freedesktop/stereo/alarm-clock-elapsed.oga";
    let sound_path = custom_sound.unwrap_or(default_sound).to_string();
    let vol_float = (volume as f64 / 100.0).clamp(0.01, 1.0);
    let pa_vol = ((volume as f64 / 100.0) * 65536.0).round() as u64;

    std::thread::spawn(move || {
        let pw_res = std::process::Command::new("pw-play")
            .arg("--volume")
            .arg(format!("{vol_float:.2}"))
            .arg(&sound_path)
            .status();

        if pw_res.is_err() || !pw_res.unwrap().success() {
            let pa_res = std::process::Command::new("paplay")
                .arg(format!("--volume={pa_vol}"))
                .arg(&sound_path)
                .status();

            if pa_res.is_err() || !pa_res.unwrap().success() {
                let _ = std::process::Command::new("canberra-gtk-play")
                    .arg("-i")
                    .arg("alarm-clock-elapsed")
                    .status();
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn huge_or_infinite_durations_are_refused_not_panicking() {
        for input in [
            "inf",
            "1e99",
            "1e99m",
            "99999999999999999999m",
            "99999999999999999999",
            "18446744073709551615:00",
            "18446744073709551615:00:00",
            "100h",
        ] {
            assert_eq!(parse_duration(input), None, "{input}");
            assert_eq!(parse_duration_and_label(input), None, "{input}");
        }
    }

    #[test]
    fn durations_up_to_the_limit_still_parse() {
        assert_eq!(parse_duration("99h"), Some(MAX_DURATION));
        assert_eq!(parse_duration("5m"), Some(Duration::from_secs(300)));
        assert_eq!(parse_duration("10:00"), Some(Duration::from_secs(600)));
    }

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn durations_parse_as_people_type_them() {
        for (input, expected) in [
            ("90s", 90),
            ("90sec", 90),
            ("90 seconds", 90),
            ("5", 300),
            ("5m", 300),
            ("5min", 300),
            ("5 min", 300),
            ("5 MIN", 300),
            ("1h", 3600),
            ("1.5h", 5400),
            ("1h30m", 5400),
            ("1h 30m", 5400),
            ("1h30", 5400),
            ("1h 30", 5400),
            ("1 hour 30 minutes", 5400),
            ("2m30", 150),
            ("1h30m15s", 5415),
            ("05:00", 300),
            ("1:30:00", 5400),
            ("0.5m", 30),
        ] {
            assert_eq!(parse_duration(input), Some(secs(expected)), "{input}");
        }
    }

    #[test]
    fn words_after_the_duration_are_its_label() {
        assert_eq!(
            parse_duration_and_label("10 min Tea"),
            Some((secs(600), Some("Tea".into())))
        );
        assert_eq!(
            parse_duration_and_label("15m Green tea"),
            Some((secs(900), Some("Green tea".into())))
        );
        assert_eq!(
            parse_duration_and_label("25 Pomodoro"),
            Some((secs(1500), Some("Pomodoro".into())))
        );
        assert_eq!(
            parse_duration_and_label("10:00 Pasta"),
            Some((secs(600), Some("Pasta".into())))
        );
        assert_eq!(parse_duration_and_label("1h30"), Some((secs(5400), None)));
        // A second bare number is the label, not more minutes.
        assert_eq!(
            parse_duration_and_label("5 10"),
            Some((secs(300), Some("10".into())))
        );
    }

    #[test]
    fn nonsense_is_not_a_duration() {
        for input in [
            "", "   ", "Tea", "min", "0", "0m", "0:00", "5x", "1.2.3m", "-5m", "1:2:3:4", "5m!",
        ] {
            assert_eq!(parse_duration_and_label(input), None, "{input:?}");
        }
        // timer_add takes a duration alone.
        assert_eq!(parse_duration("5m Tea"), None);
    }

    #[test]
    fn each_run_gets_the_next_number_after_the_history_is_full() {
        let mut stopwatch = Stopwatch::new();
        for _ in 0..7 {
            stopwatch.start();
            stopwatch.accumulated = secs(1);
            stopwatch.pause();
            stopwatch.reset("12:00:00");
        }
        let numbers: Vec<usize> = stopwatch.history.iter().map(|run| run.index).collect();
        assert_eq!(numbers, [7, 6, 5, 4, 3]);
    }

    fn scratch_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("chrono-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn plugin_with(timers: Vec<ActiveTimer>) -> ChronoPlugin {
        let mut plugin = ChronoPlugin::new(Settings::default(), scratch_dir("unsaved"));
        plugin.timers = timers;
        plugin.selected_cities.clear();
        plugin
    }

    #[test]
    fn cities_volume_and_history_outlast_a_restart() {
        let dir = scratch_dir("saved");
        let mut plugin = ChronoPlugin::new(Settings::default(), dir.clone());
        assert_eq!(plugin.selected_cities, ["paris", "tokyo", "new_york"]);
        plugin.selected_cities = vec!["mumbai".into()];
        plugin.alarm_volume = 35;
        plugin.stopwatch.start();
        plugin.stopwatch.accumulated = secs(3);
        plugin.stopwatch.pause();
        plugin.stopwatch.reset("12:00:00");
        plugin.save();
        assert!(!dir.join("state.json.tmp").exists());

        let again = ChronoPlugin::new(Settings::default(), dir.clone());
        assert_eq!(again.selected_cities, ["mumbai"]);
        assert_eq!(again.alarm_volume, 35);
        assert_eq!(again.stopwatch.history, plugin.stopwatch.history);
        assert_eq!(again.stopwatch.runs_saved, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_broken_or_odd_saved_state_is_survivable() {
        let dir = scratch_dir("broken");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("state.json"), "{ not json").unwrap();
        let plugin = ChronoPlugin::new(Settings::default(), dir.clone());
        assert_eq!(plugin.selected_cities.len(), 3);

        std::fs::write(
            dir.join("state.json"),
            r#"{"selected_cities":["tokyo","atlantis"],"alarm_volume":900}"#,
        )
        .unwrap();
        let plugin = ChronoPlugin::new(Settings::default(), dir.clone());
        assert_eq!(plugin.selected_cities, ["tokyo"]);
        assert_eq!(plugin.alarm_volume, 100);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_paused_timer_stays_active_so_resume_finds_it() {
        let mut plugin = plugin_with(vec![
            ActiveTimer::new("t1".into(), "Tea".into(), secs(60)),
            ActiveTimer::new("t2".into(), "Pasta".into(), secs(600)),
        ]);
        assert_eq!(plugin.primary_timer().unwrap().id, "t1");

        // What timer_pause without an id does.
        let index = plugin.timer_index(None).unwrap();
        plugin.timers[index].toggle_pause();
        plugin.focused_timer = Some(plugin.timers[index].id.clone());
        assert_eq!(plugin.primary_timer().unwrap().id, "t1");

        // Gone, the next one takes over.
        plugin.timers.remove(0);
        assert_eq!(plugin.primary_timer().unwrap().id, "t2");
    }

    #[test]
    fn a_running_timer_comes_before_a_paused_one() {
        let mut short = ActiveTimer::new("t1".into(), String::new(), secs(30));
        short.pause();
        let plugin = plugin_with(vec![
            short,
            ActiveTimer::new("t2".into(), String::new(), secs(600)),
        ]);
        assert_eq!(plugin.primary_timer().unwrap().id, "t2");
    }

    #[test]
    fn world_clocks_read_zones_without_touching_tz() {
        let here = jiff::Timestamp::from_second(1_765_000_000)
            .unwrap()
            .to_zoned(TimeZone::get("Europe/Paris").unwrap());
        let selected = vec!["tokyo".to_string(), "nowhere".to_string()];
        let clocks = world_clocks(&selected, &here);
        assert_eq!(clocks.len(), 1, "unknown ids are left out");
        let tokyo = &clocks["tokyo"];
        assert_eq!(tokyo["utc_offset"], 9 * 3600);
        assert_eq!(tokyo["offset"], "+8h");
    }

    #[test]
    fn offsets_show_hours_and_minutes() {
        assert_eq!(format_offset(0), "Same time");
        assert_eq!(format_offset(8 * 3600), "+8h");
        assert_eq!(format_offset(-5 * 3600), "-5h");
        // Paris to Mumbai in winter, Kathmandu, Newfoundland.
        assert_eq!(format_offset(4 * 3600 + 1800), "+4h30");
        assert_eq!(format_offset(4 * 3600 + 2700), "+4h45");
        assert_eq!(format_offset(-(3 * 3600 + 1800)), "-3h30");
        assert_eq!(format_offset(-1800), "-0h30");
    }

    #[test]
    fn the_hour_switch_keeps_the_rest_of_the_clock_format() {
        assert_eq!(hour_format("%H:%M:%S", false), "%H:%M:%S");
        assert_eq!(hour_format("%H:%M:%S", true), "%-I:%M:%S %p");
        assert_eq!(hour_format("%H:%M", true), "%-I:%M %p");
        assert_eq!(hour_format("%-H:%M", true), "%-I:%M %p");
        assert_eq!(hour_format("%I:%M %p", false), "%H:%M");
        assert_eq!(hour_format("%l:%M%P", false), "%k:%M");
        assert_eq!(hour_format("%I:%M %p", true), "%I:%M %p");
    }

    #[test]
    fn a_format_jiff_cannot_write_falls_back() {
        let here = jiff::Timestamp::UNIX_EPOCH.to_zoned(TimeZone::UTC);
        assert_eq!(strftime("%H:%M:%S", &here), "00:00:00");
        assert_eq!(strftime("%!", &here), "00:00:00");
        assert_eq!(strftime(DATE_FORMAT, &here), "Thursday, January 1, 1970");
    }

    #[test]
    fn adding_time_stops_at_the_limit() {
        let mut timer = ActiveTimer::new("t1".into(), String::new(), MAX_DURATION);
        timer.add(MAX_DURATION);
        assert!(timer.left(Instant::now()) <= MAX_DURATION);
        timer.pause();
        timer.add(Duration::from_secs(u64::MAX));
        assert!(timer.left(Instant::now()) <= MAX_DURATION);
        assert!(timer.left(Instant::now()) > MAX_DURATION - secs(1));
    }

    #[test]
    fn the_loop_wakes_for_the_first_timer_to_end_or_the_zone_refresh() {
        let mut plugin = plugin_with(vec![
            ActiveTimer::new("t1".into(), String::new(), secs(600)),
            ActiveTimer::new("t2".into(), String::new(), secs(5)),
        ]);
        let t2_end = plugin.timers[1].target().unwrap();
        assert_eq!(plugin.next_wake(), t2_end);
        plugin.timers[1].pause();
        assert_eq!(plugin.next_wake(), plugin.refresh_at);
    }

    #[test]
    fn the_state_stays_the_same_while_nothing_happens() {
        let mut plugin = plugin_with(vec![ActiveTimer::new("t1".into(), String::new(), secs(60))]);
        plugin.stopwatch.start();
        plugin.stopwatch.lap();
        let before = plugin.state();
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(plugin.state(), before);
        assert_eq!(plugin.bubble_payload(), plugin.bubble_payload());
        plugin.timers[0].pause();
        assert_ne!(plugin.state(), before);
    }

    /// Plays mochid over a socket: hello, then commands, reading what the
    /// plugin sends back.
    mod session {
        use super::*;
        use mochi_sdk::protocol::plugin::{CompositorState, FromPlugin, ToPlugin};
        use mochi_sdk::{ArgValue, Args};
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
        use tokio::net::UnixStream;
        use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};

        struct Mochid {
            lines: Lines<BufReader<OwnedReadHalf>>,
            writer: OwnedWriteHalf,
            next: u64,
        }

        impl Mochid {
            async fn start(session_dir: PathBuf) -> Self {
                let (mochid, plugin) = UnixStream::pair().unwrap();
                let (reader, mut writer) = mochid.into_split();
                let hello = ToPlugin::Hello {
                    api: mochi_sdk::API,
                    version: "test".into(),
                    module: "chrono".into(),
                    // Tests stay quiet and leave the media alone.
                    settings: json!({ "sound": false, "pause_media": false }),
                    data_dir: session_dir.clone(),
                    session_dir,
                    compositor: CompositorState::default(),
                };
                writer
                    .write_all(&mochi_sdk::protocol::encode(&hello).unwrap())
                    .await
                    .unwrap();
                tokio::spawn(async move {
                    let ctx = ModuleCtx::over(plugin).await.unwrap();
                    run(ctx).await.unwrap();
                });
                let mut mochid = Self {
                    lines: BufReader::new(reader).lines(),
                    writer,
                    next: 0,
                };
                assert!(matches!(
                    mochid.read().await,
                    Some(FromPlugin::Hello { .. })
                ));
                mochid
            }

            /// The next message, or `None` when none comes for `wait`.
            async fn read_within(&mut self, wait: Duration) -> Option<FromPlugin> {
                let line = tokio::time::timeout(wait, self.lines.next_line())
                    .await
                    .ok()?;
                Some(mochi_sdk::protocol::decode(&line.unwrap()?).unwrap())
            }

            async fn read(&mut self) -> Option<FromPlugin> {
                self.read_within(Duration::from_secs(2)).await
            }

            /// Runs an action; returns its reply's error and the messages
            /// sent before it.
            async fn command(
                &mut self,
                action: &str,
                args: &[(&str, &str)],
            ) -> (Option<String>, Vec<FromPlugin>) {
                self.next += 1;
                let id = self.next;
                let args: Args = args
                    .iter()
                    .map(|(name, value)| (name.to_string(), ArgValue::String(value.to_string())))
                    .collect();
                let command = ToPlugin::Command {
                    id,
                    action: action.into(),
                    args,
                };
                self.writer
                    .write_all(&mochi_sdk::protocol::encode(&command).unwrap())
                    .await
                    .unwrap();
                let mut before = Vec::new();
                loop {
                    match self.read().await.expect("a reply") {
                        FromPlugin::Reply { id: got, error, .. } if got == id => {
                            return (error, before);
                        }
                        other => before.push(other),
                    }
                }
            }
        }

        fn publishes(messages: &[FromPlugin]) -> usize {
            messages
                .iter()
                .filter(|m| matches!(m, FromPlugin::PublishState { .. }))
                .count()
        }

        #[tokio::test]
        async fn the_plugin_publishes_on_change_and_refuses_unknown_ids() {
            let dir = scratch_dir("session");
            let mut mochid = Mochid::start(dir.clone()).await;
            assert!(matches!(
                mochid.read().await,
                Some(FromPlugin::PublishState { .. })
            ));

            let (error, sent) = mochid
                .command("timer_start", &[("duration", "10 min Tea")])
                .await;
            assert_eq!(error, None);
            assert_eq!(publishes(&sent), 1);
            assert!(
                sent.iter()
                    .any(|m| matches!(m, FromPlugin::ShowBubble { .. }))
            );

            // A running timer and stopwatch: nothing more until something
            // happens.
            let (error, _) = mochid.command("stopwatch_start", &[]).await;
            assert_eq!(error, None);
            assert!(
                mochid
                    .read_within(Duration::from_millis(1200))
                    .await
                    .is_none()
            );

            // The same state again isn't sent.
            let (_, sent) = mochid.command("mode", &[("mode", "stopwatch")]).await;
            assert_eq!(publishes(&sent), 0);

            let (error, _) = mochid.command("timer_stop", &[("id", "t9")]).await;
            assert_eq!(error.as_deref(), Some("no timer with id 't9'"));
            let (error, _) = mochid
                .command("clock_add_city", &[("city", "atlantis")])
                .await;
            assert!(error.is_some());
            let (error, _) = mochid.command("timer_start", &[("duration", "inf")]).await;
            assert!(error.is_some());

            // Without an id, stop takes the active timer only.
            mochid.command("timer_start", &[("duration", "5m")]).await;
            let (error, sent) = mochid.command("timer_stop", &[]).await;
            assert_eq!(error, None);
            let Some(FromPlugin::PublishState { state }) = sent
                .into_iter()
                .find(|m| matches!(m, FromPlugin::PublishState { .. }))
            else {
                panic!("no state after timer_stop");
            };
            assert_eq!(state["timer"]["count"], 1);

            let (error, _) = mochid
                .command("clock_add_city", &[("city", "mumbai")])
                .await;
            assert_eq!(error, None);
            let saved = std::fs::read_to_string(dir.join("state.json")).unwrap();
            assert!(saved.contains("mumbai"), "{saved}");
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[tokio::test]
        async fn a_short_timer_ends_on_time() {
            let dir = scratch_dir("ends");
            let mut mochid = Mochid::start(dir.clone()).await;
            mochid.read().await;
            let (error, _) = mochid.command("timer_start", &[("duration", "1s")]).await;
            assert_eq!(error, None);
            let started = std::time::Instant::now();
            loop {
                match mochid.read().await.expect("the timer to end") {
                    FromPlugin::Present { .. } => break,
                    _ => continue,
                }
            }
            let took = started.elapsed();
            assert!(took < Duration::from_millis(1300), "{took:?}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}
