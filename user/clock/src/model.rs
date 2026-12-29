//! Core state machines for stopwatch, timers, alarms, and ISO-week month calendar.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use fe_util::datetime::{Date, Weekday, days_in_month};

/// One recorded stopwatch lap.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LapEntry {
    pub index: u32,
    pub lap_ms: u64,
    pub total_ms: u64,
}

/// Millisecond-precision stopwatch state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StopwatchState {
    pub elapsed_ms: u64,
    pub running: bool,
    pub laps: Vec<LapEntry>,
    last_lap_total_ms: u64,
}

impl StopwatchState {
    pub fn start(&mut self) {
        self.running = true;
    }

    pub fn pause(&mut self) {
        self.running = false;
    }

    pub fn toggle(&mut self) {
        self.running = !self.running;
    }

    pub fn advance_ms(&mut self, delta_ms: u64) {
        if self.running {
            self.elapsed_ms = self.elapsed_ms.saturating_add(delta_ms);
        }
    }

    pub fn record_lap(&mut self) {
        if self.elapsed_ms == 0 && !self.running {
            return;
        }
        let split = self.elapsed_ms.saturating_sub(self.last_lap_total_ms);
        self.last_lap_total_ms = self.elapsed_ms;
        let index = (self.laps.len() as u32).saturating_add(1);
        self.laps.push(LapEntry {
            index,
            lap_ms: split,
            total_ms: self.elapsed_ms,
        });
    }

    pub fn reset(&mut self) {
        self.elapsed_ms = 0;
        self.running = false;
        self.laps.clear();
        self.last_lap_total_ms = 0;
    }

    /// Returns `(fastest_index, slowest_index)` (1-based `LapEntry::index`) when at least 2 laps exist.
    pub fn extremes(&self) -> Option<(u32, u32)> {
        if self.laps.len() < 2 {
            return None;
        }
        let mut fast = &self.laps[0];
        let mut slow = &self.laps[0];
        for lap in &self.laps[1..] {
            if lap.lap_ms < fast.lap_ms {
                fast = lap;
            }
            if lap.lap_ms > slow.lap_ms {
                slow = lap;
            }
        }
        Some((fast.index, slow.index))
    }
}

/// Formats milliseconds as `MM:SS.cc` or `HH:MM:SS.cc`.
pub fn format_stopwatch_ms(ms: u64) -> String {
    let total_cs = ms / 10;
    let cs = total_cs % 100;
    let total_secs = total_cs / 100;
    let secs = total_secs % 60;
    let total_mins = total_secs / 60;
    let mins = total_mins % 60;
    let hours = total_mins / 60;
    if hours > 0 {
        format!("{hours:02}:{mins:02}:{secs:02}.{cs:02}")
    } else {
        format!("{mins:02}:{secs:02}.{cs:02}")
    }
}

/// Formats whole seconds as `HH:MM:SS` or `MM:SS`.
pub fn format_duration_hms(total_secs: u64) -> String {
    let secs = total_secs % 60;
    let total_mins = total_secs / 60;
    let mins = total_mins % 60;
    let hours = total_mins / 60;
    if hours > 0 {
        format!("{hours:02}:{mins:02}:{secs:02}")
    } else {
        format!("{mins:02}:{secs:02}")
    }
}

/// A countdown timer that triggers a desktop notification when it reaches zero.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimerItem {
    pub id: u32,
    pub label: String,
    pub duration_ms: u64,
    pub remaining_ms: u64,
    pub running: bool,
    pub finished: bool,
    pub notified: bool,
}

impl TimerItem {
    pub fn new(id: u32, label: String, duration_secs: u64) -> Result<TimerItem, &'static str> {
        if duration_secs == 0 {
            return Err("Enter a timer duration greater than zero.");
        }
        if duration_secs > 99 * 3600 + 59 * 60 + 59 {
            return Err("Timer duration cannot exceed 99 hours, 59 minutes, and 59 seconds.");
        }
        let duration_ms = duration_secs.saturating_mul(1000);
        let clean_label = if label.trim().is_empty() {
            format!("Timer ({})", format_duration_hms(duration_secs))
        } else {
            label.trim().to_string()
        };
        Ok(TimerItem {
            id,
            label: clean_label,
            duration_ms,
            remaining_ms: duration_ms,
            running: true,
            finished: false,
            notified: false,
        })
    }

    /// Advances the timer by `delta_ms`; returns `true` on the tick it transitions to finished.
    pub fn advance_ms(&mut self, delta_ms: u64) -> bool {
        if !self.running || self.finished {
            return false;
        }
        if delta_ms >= self.remaining_ms {
            self.remaining_ms = 0;
            self.running = false;
            self.finished = true;
            if !self.notified {
                self.notified = true;
                return true;
            }
            return false;
        }
        self.remaining_ms -= delta_ms;
        false
    }

    pub fn progress_fraction(&self) -> f32 {
        if self.duration_ms == 0 {
            return 1.0;
        }
        let done = self.duration_ms.saturating_sub(self.remaining_ms);
        (done as f32 / self.duration_ms as f32).clamp(0.0, 1.0)
    }

    pub fn remaining_display_secs(&self) -> u64 {
        if self.remaining_ms == 0 {
            0
        } else {
            self.remaining_ms.div_ceil(1000)
        }
    }

    pub fn toggle(&mut self) {
        if self.finished {
            self.reset();
            self.running = true;
        } else {
            self.running = !self.running;
        }
    }

    pub fn reset(&mut self) {
        self.remaining_ms = self.duration_ms;
        self.running = false;
        self.finished = false;
        self.notified = false;
    }

    pub fn dismiss(&mut self) {
        self.finished = false;
        self.running = false;
        self.remaining_ms = self.duration_ms;
        self.notified = false;
    }
}

/// A scheduled local-time alarm with optional weekday repetition and snooze.
/// `days_mask` bits: bit 0 = Mon, bit 1 = Tue, ..., bit 6 = Sun. `0` = one-shot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AlarmItem {
    pub id: u32,
    pub hour: u8,
    pub minute: u8,
    pub label: String,
    pub enabled: bool,
    pub days_mask: u8,
    pub ringing: bool,
    pub snooze_until_unix: Option<i64>,
    pub last_triggered_minute: Option<i64>,
}

impl AlarmItem {
    pub fn new(
        id: u32,
        hour: u8,
        minute: u8,
        label: String,
        days_mask: u8,
    ) -> Result<AlarmItem, &'static str> {
        if hour > 23 {
            return Err("Alarm hour must be between 0 and 23.");
        }
        if minute > 59 {
            return Err("Alarm minute must be between 0 and 59.");
        }
        let clean_label = if label.trim().is_empty() {
            String::from("Alarm")
        } else {
            label
                .trim()
                .chars()
                .filter(|&c| c != '|' && c != ';' && c != '\n' && c != '\r')
                .collect()
        };
        Ok(AlarmItem {
            id,
            hour,
            minute,
            label: clean_label,
            enabled: true,
            days_mask: days_mask & 0x7F,
            ringing: false,
            snooze_until_unix: None,
            last_triggered_minute: None,
        })
    }

    pub fn matches_weekday(&self, wd: Weekday) -> bool {
        if self.days_mask == 0 {
            return true;
        }
        let bit = 1u8 << (wd.number_from_monday() - 1);
        (self.days_mask & bit) != 0
    }

    pub fn repeat_summary(&self) -> String {
        match self.days_mask & 0x7F {
            0 => String::from("Once"),
            0x7F => String::from("Every day"),
            0x1F => String::from("Weekdays"),
            0x60 => String::from("Weekends"),
            mask => {
                let names = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
                let mut parts = Vec::new();
                for (i, n) in names.iter().enumerate() {
                    if (mask & (1u8 << i)) != 0 {
                        parts.push(*n);
                    }
                }
                parts.join(", ")
            }
        }
    }

    pub fn format_time(&self, use_24h: bool) -> String {
        if use_24h {
            format!("{:02}:{:02}", self.hour, self.minute)
        } else {
            let (h12, p) = match self.hour {
                0 => (12, "AM"),
                1..=11 => (self.hour, "AM"),
                12 => (12, "PM"),
                _ => (self.hour - 12, "PM"),
            };
            format!("{h12:02}:{:02} {p}", self.minute)
        }
    }

    /// Evaluates whether this alarm should start ringing at the given local time and UTC timestamp.
    /// Returns `true` on the tick it transitions to `ringing = true`.
    pub fn check_trigger(
        &mut self,
        utc_secs: i64,
        local_hour: u8,
        local_minute: u8,
        local_weekday: Weekday,
    ) -> bool {
        if !self.enabled || self.ringing {
            return false;
        }
        if let Some(until) = self.snooze_until_unix {
            if utc_secs >= until {
                self.snooze_until_unix = None;
                self.ringing = true;
                self.last_triggered_minute = Some(utc_secs.div_euclid(60));
                return true;
            }
            return false;
        }
        let minute_bucket = utc_secs.div_euclid(60);
        if self.last_triggered_minute == Some(minute_bucket) {
            return false;
        }
        if local_hour == self.hour
            && local_minute == self.minute
            && self.matches_weekday(local_weekday)
        {
            self.ringing = true;
            self.last_triggered_minute = Some(minute_bucket);
            if self.days_mask == 0 {
                // One-shot alarm stays ringing until dismissed, then disables on dismiss.
            }
            return true;
        }
        false
    }

    pub fn dismiss(&mut self) {
        self.ringing = false;
        self.snooze_until_unix = None;
        if self.days_mask == 0 {
            self.enabled = false;
        }
    }

    pub fn snooze(&mut self, utc_secs: i64, snooze_secs: i64) {
        self.ringing = false;
        self.snooze_until_unix = Some(utc_secs.saturating_add(snooze_secs));
    }

    pub fn serialize(&self) -> String {
        let safe_label: String = self
            .label
            .chars()
            .filter(|&c| c != '|' && c != ';' && c != '\n' && c != '\r')
            .collect();
        format!(
            "{:02}:{:02}|{}|{}|{}",
            self.hour,
            self.minute,
            if self.enabled { 1 } else { 0 },
            self.days_mask & 0x7F,
            safe_label
        )
    }

    pub fn deserialize(s: &str, id: u32) -> Option<AlarmItem> {
        let mut parts = s.splitn(4, '|');
        let hm = parts.next()?.trim();
        let enabled = parts.next()?.trim() != "0";
        let days_mask = parts.next()?.trim().parse::<u8>().ok()? & 0x7F;
        let label = parts.next().unwrap_or("Alarm").trim().to_string();
        let (h_str, m_str) = hm.split_once(':')?;
        let hour = h_str.parse::<u8>().ok()?;
        let minute = m_str.parse::<u8>().ok()?;
        let mut item = AlarmItem::new(id, hour, minute, label, days_mask).ok()?;
        item.enabled = enabled;
        Some(item)
    }
}

/// One cell in a rendered 6-row month calendar grid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CalendarCell {
    pub date: Date,
    pub in_month: bool,
}

/// One week row in a month calendar grid with its exact ISO-8601 week number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CalendarRow {
    pub iso_week: u8,
    pub days: [CalendarCell; 7],
}

/// Builds a 6-row month calendar grid for `(year, month)` with ISO week numbers.
pub fn build_calendar_rows(year: i32, month: u8, week_starts_monday: bool) -> [CalendarRow; 6] {
    let first = Date::new(year, month, 1).unwrap_or(Date::EPOCH);
    let offset = if week_starts_monday {
        (first.weekday().number_from_monday() - 1) as i64
    } else {
        first.weekday().number_from_sunday() as i64
    };
    let start_date = first.add_days(-offset).unwrap_or(first);

    let dummy_cell = CalendarCell {
        date: Date::EPOCH,
        in_month: false,
    };
    let mut rows = [CalendarRow {
        iso_week: 1,
        days: [dummy_cell; 7],
    }; 6];

    for (r, row) in rows.iter_mut().enumerate() {
        for (c, cell) in row.days.iter_mut().enumerate() {
            let d = start_date
                .add_days((r * 7 + c) as i64)
                .unwrap_or(start_date);
            *cell = CalendarCell {
                date: d,
                in_month: d.year() == year && d.month() == month,
            };
        }
        // Use Thursday of the displayed week (or Monday when week_starts_monday) for the ISO week.
        let probe = if week_starts_monday {
            row.days[3].date
        } else {
            row.days[4].date
        };
        row.iso_week = probe.iso_week().week;
    }

    let _ = days_in_month(year, month);
    rows
}
