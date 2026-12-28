//! `top`: a full screen view of the processors, the memory and the processes,
//! refreshed once a second. Only lines that changed are written again.

use fe_ulib::collections::BTreeMap;
use fe_ulib::io::{Read, Write};
use fe_ulib::poll::{self, POLLIN};
use fe_ulib::prelude::*;
use fe_ulib::sys::{self, ProcState, SysInfo};
use fe_ulib::time::Instant;
use fe_ulib::{Errno, io, process, signal, term, thread};
use fe_util::args::Command;
use fe_util::text::size::{human_size, human_size_short};
use fe_util::text::width::str_width;
use fe_util::text::wrap::{clip, pad_end};
use fe_util::tz::TimeZone;

use super::signals::parse_signal;
use super::{Proc, list, percent, state_letter, tree};
use crate::common::{self, Accounts};

/// What one look at the system found.
struct Sample {
    at: Instant,
    info: SysInfo,
    procs: Vec<Proc>,
}

fn sample() -> fe_ulib::Result<Sample> {
    Ok(Sample {
        at: Instant::now(),
        info: sys::info()?,
        procs: list()?,
    })
}

/// The busy share of each processor between two looks, in percent.
fn core_usage(before: &SysInfo, after: &SysInfo) -> Vec<f32> {
    let cores = (after.cpus as usize).min(after.cpu_busy_ns.len());
    (0..cores)
        .map(|i| {
            let busy = after.cpu_busy_ns[i].saturating_sub(before.cpu_busy_ns[i]);
            let idle = after.cpu_idle_ns[i].saturating_sub(before.cpu_idle_ns[i]);
            percent(busy, busy.saturating_add(idle))
        })
        .collect()
}

/// The processor share of every process between two looks, where 100 is one
/// processor. A process that is new is measured over its own life.
fn process_usage(
    before: &[Proc],
    after: &[Proc],
    elapsed_ns: u64,
    uptime_ns: u64,
) -> BTreeMap<i32, f32> {
    let old: BTreeMap<i32, (u64, u64)> = before
        .iter()
        .map(|p| (p.pid, (p.start_ns, p.cpu_ns)))
        .collect();
    after
        .iter()
        .map(|p| {
            let share = match old.get(&p.pid) {
                // The same number with another start is another process.
                Some(&(start, cpu)) if start == p.start_ns => {
                    percent(p.cpu_ns.saturating_sub(cpu), elapsed_ns)
                }
                _ => {
                    let age = uptime_ns.saturating_sub(p.start_ns);
                    percent(p.cpu_ns, age.max(elapsed_ns))
                }
            };
            (p.pid, share)
        })
        .collect()
}

/// What the list is ordered by.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Sort {
    Cpu,
    Memory,
    Time,
    Pid,
}

/// A key press.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Key {
    Char(char),
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
    Enter,
    Escape,
    Backspace,
    Interrupt,
}

/// Split what was read from the terminal into keys.
fn parse_keys(input: &[u8]) -> Vec<Key> {
    let mut keys = Vec::new();
    let mut at = 0;
    while at < input.len() {
        let rest = &input[at..];
        let sequences: [(&[u8], Key); 12] = [
            (b"\x1b[A", Key::Up),
            (b"\x1b[B", Key::Down),
            (b"\x1bOA", Key::Up),
            (b"\x1bOB", Key::Down),
            (b"\x1b[5~", Key::PageUp),
            (b"\x1b[6~", Key::PageDown),
            (b"\x1b[H", Key::Home),
            (b"\x1b[F", Key::End),
            (b"\x1bOH", Key::Home),
            (b"\x1bOF", Key::End),
            (b"\x1b[1~", Key::Home),
            (b"\x1b[4~", Key::End),
        ];
        if let Some((sequence, key)) = sequences.iter().find(|(s, _)| rest.starts_with(s)) {
            keys.push(*key);
            at += sequence.len();
            continue;
        }
        if rest.len() > 2 && rest[0] == 0x1b && (rest[1] == b'[' || rest[1] == b'O') {
            // Some other key: skip to the letter that ends it.
            let end = rest[2..]
                .iter()
                .position(|b| (0x40..=0x7e).contains(b))
                .map_or(rest.len(), |i| i + 3);
            at += end;
            continue;
        }
        keys.push(match rest[0] {
            b'\r' | b'\n' => Key::Enter,
            0x1b => Key::Escape,
            0x7f | 0x08 => Key::Backspace,
            0x03 | 0x04 => Key::Interrupt,
            b if (0x20..0x7f).contains(&b) => Key::Char(char::from(b)),
            _ => {
                at += 1;
                continue;
            }
        });
        at += 1;
    }
    keys
}

/// What is being typed at the bottom of the screen.
#[derive(Clone, PartialEq, Eq, Debug)]
enum Prompt {
    KillPid,
    KillSignal(i32),
    RenicePid,
    ReniceValue(i32),
}

/// Something `top` should do after a key.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Action {
    Nothing,
    Quit,
    Refresh,
    Kill(i32, i32),
    Renice(i32, i32),
}

/// What the user has chosen.
struct View {
    sort: Sort,
    tree: bool,
    help: bool,
    /// Row of the selected process in the list as shown.
    selected: usize,
    /// First row that is shown.
    top: usize,
    /// The process on the selected row, so that it stays selected when the
    /// order changes.
    selected_pid: Option<i32>,
    /// True once the user has moved the selection.
    following: bool,
    prompt: Option<(Prompt, String)>,
    message: String,
    /// Number of list rows at the last drawing, for page up and down.
    page: usize,
}

impl View {
    fn new() -> View {
        View {
            sort: Sort::Cpu,
            tree: false,
            help: false,
            selected: 0,
            top: 0,
            selected_pid: None,
            following: false,
            prompt: None,
            message: String::new(),
            page: 10,
        }
    }

    /// The processes in the order shown, with tree lines.
    fn order(&self, procs: &[Proc], usage: &BTreeMap<i32, f32>) -> Vec<(usize, String)> {
        let mut sorted: Vec<Proc> = procs.to_vec();
        let share = |p: &Proc| usage.get(&p.pid).copied().unwrap_or(0.0);
        match self.sort {
            Sort::Cpu => sorted.sort_by(|a, b| {
                share(b)
                    .total_cmp(&share(a))
                    .then(b.cpu_ns.cmp(&a.cpu_ns))
                    .then(a.pid.cmp(&b.pid))
            }),
            Sort::Memory => sorted.sort_by(|a, b| b.mem.cmp(&a.mem).then(a.pid.cmp(&b.pid))),
            Sort::Time => sorted.sort_by(|a, b| b.cpu_ns.cmp(&a.cpu_ns).then(a.pid.cmp(&b.pid))),
            Sort::Pid => sorted.sort_by_key(|p| p.pid),
        }
        let index: BTreeMap<i32, usize> =
            procs.iter().enumerate().map(|(i, p)| (p.pid, i)).collect();
        let rows: Vec<(usize, String)> = if self.tree {
            tree(&sorted)
        } else {
            (0..sorted.len()).map(|i| (i, String::new())).collect()
        };
        rows.into_iter()
            .filter_map(|(i, branch)| index.get(&sorted[i].pid).map(|&at| (at, branch)))
            .collect()
    }

    /// Keep the selection on its process and on the screen.
    fn settle(&mut self, pids: &[i32], page: usize) {
        self.page = page.max(1);
        if self.following
            && let Some(at) = self
                .selected_pid
                .and_then(|pid| pids.iter().position(|&p| p == pid))
        {
            self.selected = at;
        }
        self.selected = self.selected.min(pids.len().saturating_sub(1));
        self.selected_pid = pids.get(self.selected).copied();
        if self.selected < self.top {
            self.top = self.selected;
        } else if self.selected >= self.top + self.page {
            self.top = self.selected + 1 - self.page;
        }
        self.top = self.top.min(pids.len().saturating_sub(self.page));
    }

    fn move_to(&mut self, row: usize) {
        self.selected = row;
        self.following = false;
        self.selected_pid = None;
    }

    fn handle(&mut self, key: Key) -> Action {
        if key == Key::Interrupt {
            return Action::Quit;
        }
        if self.prompt.is_some() {
            return self.handle_prompt(key);
        }
        self.message.clear();
        match key {
            Key::Char('q') => return Action::Quit,
            Key::Char('P' | 'p') => self.sort = Sort::Cpu,
            Key::Char('M' | 'm') => self.sort = Sort::Memory,
            Key::Char('T') => self.sort = Sort::Time,
            Key::Char('N' | 'n') => self.sort = Sort::Pid,
            Key::Char('t') => self.tree = !self.tree,
            Key::Char('h' | '?') => self.help = !self.help,
            Key::Escape => self.help = false,
            Key::Char(' ') => return Action::Refresh,
            Key::Char(c @ ('k' | 'r')) => {
                let prompt = if c == 'k' {
                    Prompt::KillPid
                } else {
                    Prompt::RenicePid
                };
                let selected = self.selected_pid.map_or(String::new(), |p| p.to_string());
                // The number must not change while the user looks at it.
                self.prompt = Some((prompt, selected));
            }
            Key::Up => self.arrow(self.selected.saturating_sub(1)),
            Key::Down => self.arrow(self.selected.saturating_add(1)),
            Key::PageUp => self.arrow(self.selected.saturating_sub(self.page)),
            Key::PageDown => self.arrow(self.selected.saturating_add(self.page)),
            Key::Home => self.move_to(0),
            Key::End => self.arrow(usize::MAX),
            _ => {}
        }
        Action::Nothing
    }

    /// Move the selection and then stay with the process found there.
    fn arrow(&mut self, row: usize) {
        self.selected = row;
        self.selected_pid = None;
        self.following = true;
    }

    fn handle_prompt(&mut self, key: Key) -> Action {
        let Some((prompt, mut text)) = self.prompt.take() else {
            return Action::Nothing;
        };
        match key {
            Key::Escape => return Action::Nothing,
            Key::Backspace => {
                text.pop();
            }
            Key::Char(c) if text.len() < 16 => text.push(c),
            Key::Enter => return self.finish_prompt(prompt, text.trim()),
            _ => {}
        }
        self.prompt = Some((prompt, text));
        Action::Nothing
    }

    fn finish_prompt(&mut self, prompt: Prompt, text: &str) -> Action {
        match prompt {
            Prompt::KillPid | Prompt::RenicePid => match text.parse::<i32>() {
                // Zero and negative numbers name groups, too much to do by
                // accident here.
                Ok(pid) if pid > 0 => {
                    self.prompt = Some(if prompt == Prompt::KillPid {
                        (Prompt::KillSignal(pid), "TERM".into())
                    } else {
                        (Prompt::ReniceValue(pid), String::new())
                    });
                }
                _ => self.message = "Not a process number".into(),
            },
            Prompt::KillSignal(pid) => match parse_signal(text) {
                Some(signal) if signal > 0 => return Action::Kill(pid, signal),
                _ => self.message = "Not a signal".into(),
            },
            Prompt::ReniceValue(pid) => match text.parse::<i32>() {
                Ok(n) if (-10..=10).contains(&n) => return Action::Renice(pid, n),
                _ => self.message = "Priorities go from -10 to 10".into(),
            },
        }
        Action::Nothing
    }

    fn bottom_line(&self) -> String {
        match &self.prompt {
            Some((Prompt::KillPid, text)) => format!("Process to signal: {text}"),
            Some((Prompt::KillSignal(pid), text)) => format!("Signal for process {pid}: {text}"),
            Some((Prompt::RenicePid, text)) => format!("Process to renice: {text}"),
            Some((Prompt::ReniceValue(pid), text)) => {
                format!("Priority for process {pid} (-10 to 10): {text}")
            }
            None if !self.message.is_empty() => self.message.clone(),
            None => {
                "q quit  P cpu  M memory  T time  N number  t tree  k kill  r renice  h help".into()
            }
        }
    }
}

/// How a line is drawn.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Style {
    Plain,
    Heading,
    Selected,
    /// A line with bars, whose bar characters are coloured.
    Bars,
}

/// One line of the screen, already cut to the width.
#[derive(Clone, PartialEq, Eq, Debug)]
struct Line {
    text: String,
    style: Style,
}

fn line(text: impl Into<String>, style: Style) -> Line {
    Line {
        text: text.into(),
        style,
    }
}

/// A bar such as `name [||||      ]  41%`, `width` columns in all.
fn bar(name: &str, share: f32, note: &str, width: usize) -> String {
    let inner = width.saturating_sub(str_width(name) + str_width(note) + 4);
    let share = share.clamp(0.0, 100.0);
    let filled = ((share / 100.0 * inner as f32) + 0.5) as usize;
    let filled = filled.min(inner);
    let mut out = format!("{name} [");
    out.extend(core::iter::repeat_n('|', filled));
    out.extend(core::iter::repeat_n(' ', inner - filled));
    out.push_str("] ");
    out.push_str(note);
    out
}

/// The time of processor use as `top` shows it: minutes, seconds, hundredths.
fn short_time(ns: u64) -> String {
    let hundredths = ns / 10_000_000;
    format!(
        "{}:{:02}.{:02}",
        hundredths / 6000,
        hundredths / 100 % 60,
        hundredths % 100
    )
}

/// Everything that goes on the screen.
struct Data<'a> {
    info: &'a SysInfo,
    procs: &'a [Proc],
    cores: &'a [f32],
    usage: &'a BTreeMap<i32, f32>,
    accounts: &'a Accounts,
    clock: String,
}

fn summary(data: &Data, width: usize) -> Vec<Line> {
    let info = data.info;
    let load = |v: u32| format!("{}.{:02}", v / 100, v % 100);
    let mut lines = vec![line(
        format!(
            "top - {}  up {}  load {} {} {}",
            data.clock,
            crate::system::basic::uptime_text(info.uptime_ns / 1_000_000_000),
            load(info.load[0]),
            load(info.load[1]),
            load(info.load[2]),
        ),
        Style::Plain,
    )];
    let count = |state| data.procs.iter().filter(|p| p.state == state).count();
    let mut tasks = format!(
        "Tasks: {}, {} threads, {} running, {} stopped, {} zombie",
        data.procs.len(),
        info.threads,
        count(ProcState::Running) + count(ProcState::Ready),
        count(ProcState::Stopped),
        count(ProcState::Zombie),
    );
    if info.temp_milli_c != 0 {
        tasks.push_str(&format!(
            "   {}",
            crate::system::info::celsius(info.temp_milli_c)
        ));
    }
    lines.push(line(tasks, Style::Plain));

    // Two processors side by side when there is room.
    let per_row = if width >= 80 && data.cores.len() > 1 {
        2
    } else {
        1
    };
    let bar_width = (width.saturating_sub((per_row - 1) * 2) / per_row).min(100);
    for (row, chunk) in data.cores.chunks(per_row).enumerate() {
        let bars: Vec<String> = chunk
            .iter()
            .enumerate()
            .map(|(i, &share)| {
                let name = format!("CPU{}", row * per_row + i);
                bar(&name, share, &format!("{share:5.1}%"), bar_width)
            })
            .collect();
        lines.push(line(bars.join("  "), Style::Bars));
    }
    let used = info.mem_total.saturating_sub(info.mem_free);
    let note = format!("{} / {}", human_size(used), human_size(info.mem_total));
    let mem_width = width.min(bar_width * per_row + (per_row - 1) * 2);
    lines.push(line(
        bar("Mem ", percent(used, info.mem_total), &note, mem_width),
        Style::Bars,
    ));
    lines
}

const HELP: &[&str] = &[
    "Keys",
    "  P  order by processor use       M  order by memory",
    "  T  order by processor time      N  order by process number",
    "  t  tree of parents and children",
    "  Up, Down, Page Up, Page Down, Home, End  move the selection",
    "  k  send a signal to a process   r  change a priority",
    "  space  refresh now              q  quit",
    "",
    "Press h again to go back.",
];

/// The whole screen as lines, at most `height` of them and `width` columns wide.
fn render(view: &mut View, data: &Data, width: usize, height: usize) -> Vec<Line> {
    let mut lines = summary(data, width);
    lines.push(line("", Style::Plain));
    if view.help {
        lines.extend(HELP.iter().map(|&t| line(t, Style::Plain)));
    } else {
        lines.push(line(
            pad_end(
                "  PID USER      NI S   %CPU  %MEM     RSS      TIME+  THR COMMAND",
                width,
            ),
            Style::Heading,
        ));
        let room = height.saturating_sub(lines.len() + 1);
        let order = view.order(data.procs, data.usage);
        let pids: Vec<i32> = order.iter().map(|&(i, _)| data.procs[i].pid).collect();
        view.settle(&pids, room);
        for (row, (i, branch)) in order.iter().enumerate().skip(view.top).take(room) {
            let p = &data.procs[*i];
            let user = data.accounts.user(p.uid);
            let text = format!(
                "{:>5} {:<8} {:>3} {} {:>6.1} {:>5.1} {:>7} {:>10} {:>4} {branch}{}",
                p.pid,
                clip(&user, 8),
                p.nice,
                state_letter(p.state),
                data.usage.get(&p.pid).copied().unwrap_or(0.0),
                percent(p.mem, data.info.mem_total),
                human_size_short(p.mem),
                short_time(p.cpu_ns),
                p.threads,
                p.name,
            );
            lines.push(if row == view.selected {
                line(pad_end(clip(&text, width), width), Style::Selected)
            } else {
                line(text, Style::Plain)
            });
        }
    }
    let bottom = view.bottom_line();
    // The last line is always the prompt, however small the screen is.
    lines.truncate(height.saturating_sub(1));
    while lines.len() + 1 < height {
        lines.push(line("", Style::Plain));
    }
    lines.push(line(bottom, Style::Plain));
    for l in &mut lines {
        // Leave the last column free: writing there can scroll the screen.
        let cut = clip(&l.text, width).len();
        l.text.truncate(cut);
    }
    lines
}

/// The line with the escape codes of its style.
fn paint(line: &Line) -> String {
    match line.style {
        Style::Plain => line.text.clone(),
        Style::Heading => format!("\x1b[7;1m{}\x1b[0m", line.text),
        Style::Selected => format!("\x1b[7m{}\x1b[0m", line.text),
        Style::Bars => {
            let mut out = String::new();
            let mut inside = false;
            for c in line.text.chars() {
                if (c == '|') != inside {
                    inside = c == '|';
                    out.push_str(if inside { "\x1b[32m" } else { "\x1b[0m" });
                }
                out.push(c);
            }
            if inside {
                out.push_str("\x1b[0m");
            }
            out
        }
    }
}

/// The bytes that turn the screen showing `old` into one showing `new`.
fn changes(old: &[Line], new: &[Line]) -> String {
    let mut out = String::new();
    for (row, line) in new.iter().enumerate() {
        if old.get(row) != Some(line) {
            out.push_str(&format!("\x1b[{};1H{}\x1b[K", row + 1, paint(line)));
        }
    }
    out
}

/// Alternate screen and hidden cursor until dropped.
struct Screen;

impl Screen {
    fn enter() -> Screen {
        print!("\x1b[?1049h\x1b[?25l\x1b[2J");
        Screen
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        print!("\x1b[?25h\x1b[?1049l");
        // Nothing can be done if the terminal is gone.
        let _ = io::stdout().flush();
    }
}

fn clock(zone: &TimeZone) -> String {
    common::local_time(zone, common::now_ns(), "%H:%M:%S")
}

/// The number of the process has to be found again: `top` may have been
/// running for a long time.
fn act(view: &mut View, action: Action) {
    let result = match action {
        Action::Kill(pid, signal) => process::kill(pid, signal)
            .map(|()| format!("Sent signal {signal} to process {pid}"))
            .map_err(|e| format!("Cannot signal process {pid}: {e}")),
        Action::Renice(pid, value) => process::set_priority(pid, value)
            .map(|()| format!("Process {pid} now has priority {value}"))
            .map_err(|e| format!("Cannot renice process {pid}: {e}")),
        _ => return,
    };
    view.message = result.unwrap_or_else(|e| e);
}

/// Print one or more snapshots as plain text.
fn batch(view: &mut View, delay: Duration, count: u64, rows: usize) -> fe_ulib::Result<()> {
    let accounts = Accounts::load();
    let zone = common::timezone();
    let mut before = sample()?;
    thread::sleep(delay.min(Duration::from_millis(500)));
    for n in 0..count {
        if n > 0 {
            thread::sleep(delay);
            println!();
        }
        let now = sample()?;
        let elapsed = now.at.duration_since(before.at).as_nanos() as u64;
        let usage = process_usage(&before.procs, &now.procs, elapsed, now.info.uptime_ns);
        let cores = core_usage(&before.info, &now.info);
        let data = Data {
            info: &now.info,
            procs: &now.procs,
            cores: &cores,
            usage: &usage,
            accounts: &accounts,
            clock: clock(&zone),
        };
        let height = rows.saturating_add(16).min(now.procs.len() + 16);
        let mut lines = render(view, &data, 100, height);
        // No prompt line and no padding in plain output.
        lines.pop();
        while lines.last().is_some_and(|l| l.text.is_empty()) {
            lines.pop();
        }
        for l in &lines {
            println!("{}", l.text.trim_end());
        }
        io::stdout().flush()?;
        before = now;
    }
    Ok(())
}

fn interactive(view: &mut View, delay: Duration, count: u64) -> fe_ulib::Result<()> {
    let input = io::stdin();
    let _raw = term::RawMode::enable(&input)?;
    for s in [
        signal::SIGINT,
        signal::SIGTERM,
        signal::SIGHUP,
        signal::SIGQUIT,
        signal::SIGWINCH,
    ] {
        signal::notify(s)?;
    }
    let _screen = Screen::enter();
    let accounts = Accounts::load();
    let zone = common::timezone();
    let mut before = sample()?;
    thread::sleep(Duration::from_millis(200));
    let mut shown: Vec<Line> = Vec::new();
    let mut size = (0, 0);
    let mut updates = 0;
    loop {
        let now = sample()?;
        let elapsed = now.at.duration_since(before.at).as_nanos() as u64;
        let usage = process_usage(&before.procs, &now.procs, elapsed, now.info.uptime_ns);
        let cores = core_usage(&before.info, &now.info);
        let time = clock(&zone);
        updates += 1;
        let next = Instant::now() + delay;
        loop {
            let window = term::size(&io::stdout()).unwrap_or_default();
            let new_size = (
                usize::from(window.cols.max(1)),
                usize::from(window.rows.max(1)),
            );
            let mut out = String::new();
            if new_size != size {
                size = new_size;
                shown.clear();
                out.push_str("\x1b[2J");
            }
            let data = Data {
                info: &now.info,
                procs: &now.procs,
                cores: &cores,
                usage: &usage,
                accounts: &accounts,
                clock: time.clone(),
            };
            let lines = render(view, &data, size.0.saturating_sub(1), size.1);
            out.push_str(&changes(&shown, &lines));
            shown = lines;
            if !out.is_empty() {
                io::stdout().write_all(out.as_bytes())?;
                io::stdout().flush()?;
            }
            if count != 0 && updates >= count {
                return Ok(());
            }
            let left = next.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            let mut fds = [poll::pollfd(&input, POLLIN)];
            let ready = match poll::poll(&mut fds, Some(left)) {
                Ok(n) => n > 0,
                Err(Errno::EINTR) => false,
                Err(e) => return Err(e),
            };
            while let Some(s) = signal::take() {
                if s != signal::SIGWINCH {
                    return Ok(());
                }
            }
            if !ready {
                continue;
            }
            let mut buf = [0; 64];
            let n = io::stdin().read(&mut buf)?;
            if n == 0 {
                return Ok(());
            }
            let mut refresh = false;
            for key in parse_keys(&buf[..n.min(buf.len())]) {
                match view.handle(key) {
                    Action::Quit => return Ok(()),
                    Action::Refresh => refresh = true,
                    Action::Nothing => {}
                    action => {
                        act(view, action);
                        refresh = true;
                    }
                }
            }
            if refresh {
                break;
            }
        }
        before = now;
    }
}

pub fn main(args: &[String]) -> i32 {
    let command = Command::new("top")
        .about("Show processors, memory and processes, updated as they change.")
        .option(
            'd',
            "delay",
            "SECONDS",
            "Time between updates, 1 by default",
        )
        .option('n', "iterations", "COUNT", "Stop after this many updates")
        .flag(
            'b',
            "batch",
            "Print plain text instead of drawing the screen",
        )
        .option('r', "rows", "COUNT", "Processes per update in batch mode")
        .flag('t', "tree", "Start with the tree view")
        .flag('m', "memory", "Start ordered by memory")
        .after_help("Press h while it runs for the keys.");
    let m = match common::parse(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let delay = match m.parsed::<f32>("delay") {
        Ok(d) => d.unwrap_or(1.0),
        Err(e) => return common::usage("top", e),
    };
    if !(0.1..=3600.0).contains(&delay) {
        return common::usage("top", "the delay goes from 0.1 to 3600 seconds");
    }
    let delay = Duration::from_millis((delay * 1000.0) as u64);
    let (count, rows) = match (m.parsed::<u64>("iterations"), m.parsed::<usize>("rows")) {
        (Ok(c), Ok(r)) => (c, r.unwrap_or(20)),
        (Err(e), _) | (_, Err(e)) => return common::usage("top", e),
    };
    let mut view = View::new();
    view.tree = m.flag("tree");
    if m.flag("memory") {
        view.sort = Sort::Memory;
    }
    let result = if m.flag("batch") {
        batch(&mut view, delay, count.unwrap_or(1), rows)
    } else if !term::is_terminal(&io::stdin()) || !term::is_terminal(&io::stdout()) {
        eprintln!("top: not a terminal, use -b for plain output");
        return 1;
    } else {
        interactive(&mut view, delay, count.unwrap_or(0))
    };
    match result {
        Ok(()) => 0,
        Err(e) => common::fail("top", "cannot read the system", e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(pid: i32, ppid: i32, cpu_ns: u64, mem: u64) -> Proc {
        Proc {
            pid,
            ppid,
            cpu_ns,
            mem,
            name: format!("program{pid}"),
            ..Proc::default()
        }
    }

    #[test]
    fn usage_is_the_difference_between_two_looks() {
        let before = [p(1, 0, 1_000, 0), p(2, 0, 500, 0)];
        let mut after = [p(1, 0, 1_500, 0), p(2, 0, 100, 0)];
        // Number 2 was taken over by a new process.
        after[1].start_ns = 9_000;
        let usage = process_usage(&before, &after, 1_000, 10_000);
        assert_eq!(usage[&1], 50.0);
        assert_eq!(usage[&2], 10.0);
        let mut old = SysInfo::default();
        let mut new = SysInfo::default();
        old.cpus = 2;
        new.cpus = 2;
        new.cpu_busy_ns = [30, 0, 0, 0];
        new.cpu_idle_ns = [70, 100, 0, 0];
        assert_eq!(core_usage(&old, &new), [30.0, 0.0]);
    }

    #[test]
    fn keys_are_read_from_escape_sequences() {
        assert_eq!(
            parse_keys(b"q\x1b[A\x1b[6~\x1b[15~x\r\x7f\x03"),
            [
                Key::Char('q'),
                Key::Up,
                Key::PageDown,
                Key::Char('x'),
                Key::Enter,
                Key::Backspace,
                Key::Interrupt,
            ]
        );
        assert_eq!(parse_keys(b"\x1b"), [Key::Escape]);
    }

    #[test]
    fn killing_takes_a_number_and_a_signal() {
        let mut view = View::new();
        view.selected_pid = Some(42);
        assert_eq!(view.handle(Key::Char('k')), Action::Nothing);
        assert_eq!(view.bottom_line(), "Process to signal: 42");
        assert_eq!(view.handle(Key::Enter), Action::Nothing);
        assert_eq!(view.bottom_line(), "Signal for process 42: TERM");
        assert_eq!(view.handle(Key::Enter), Action::Kill(42, 15));
        assert!(view.prompt.is_none());

        view.handle(Key::Char('r'));
        for _ in 0..2 {
            view.handle(Key::Backspace);
        }
        view.handle(Key::Char('7'));
        view.handle(Key::Enter);
        view.handle(Key::Char('-'));
        view.handle(Key::Char('5'));
        assert_eq!(view.handle(Key::Enter), Action::Renice(7, -5));

        // A group number is refused, and so is leaving with escape.
        view.selected_pid = None;
        view.handle(Key::Char('k'));
        view.handle(Key::Char('-'));
        view.handle(Key::Char('1'));
        assert_eq!(view.handle(Key::Enter), Action::Nothing);
        assert!(view.prompt.is_none() && view.message == "Not a process number");
        view.handle(Key::Char('k'));
        view.handle(Key::Escape);
        assert!(view.prompt.is_none());
    }

    #[test]
    fn the_selection_follows_its_process() {
        let mut view = View::new();
        view.settle(&[1, 2, 3], 10);
        view.handle(Key::Down);
        view.settle(&[1, 2, 3], 10);
        assert_eq!(view.selected_pid, Some(2));
        view.settle(&[3, 1, 2], 10);
        assert_eq!((view.selected, view.selected_pid), (2, Some(2)));
        view.handle(Key::Home);
        view.settle(&[3, 1, 2], 10);
        assert_eq!(view.selected_pid, Some(3));
        // Scrolling keeps the selection visible.
        view.handle(Key::End);
        view.settle(&(1..=50).collect::<Vec<_>>(), 10);
        assert_eq!((view.selected, view.top), (49, 40));
        view.settle(&[1], 10);
        assert_eq!((view.selected, view.top), (0, 0));
    }

    fn draw(view: &mut View, width: usize, height: usize) -> Vec<Line> {
        let procs = [p(1, 0, 5_000_000_000, 1 << 20), p(2, 1, 1, 64 << 20)];
        let info = SysInfo {
            mem_total: 1 << 30,
            mem_free: 1 << 29,
            cpus: 4,
            temp_milli_c: 48_700,
            ..SysInfo::default()
        };
        let usage = BTreeMap::from([(1, 3.0), (2, 90.0)]);
        let data = Data {
            info: &info,
            procs: &procs,
            cores: &[0.0, 50.0, 100.0, 25.0],
            usage: &usage,
            accounts: &Accounts::default(),
            clock: "12:00:00".into(),
        };
        render(view, &data, width, height)
    }

    #[test]
    fn the_screen_fits_every_size() {
        for (width, height) in [(20, 3), (40, 10), (79, 24), (200, 60), (1, 1)] {
            let lines = draw(&mut View::new(), width, height);
            assert_eq!(lines.len(), height, "{width}x{height}");
            assert!(lines.iter().all(|l| str_width(&l.text) <= width));
        }
    }

    #[test]
    fn the_screen_shows_bars_and_orders_processes() {
        let mut view = View::new();
        let lines = draw(&mut view, 99, 24);
        let text: Vec<&str> = lines.iter().map(|l| l.text.as_str()).collect();
        assert!(text[1].contains("48.7 C"), "{}", text[1]);
        assert!(text[2].contains("CPU0") && text[2].contains("CPU1"));
        assert!(text[4].contains("512 MiB / 1.0 GiB"), "{}", text[4]);
        let rows: Vec<&&str> = text.iter().filter(|t| t.contains("program")).collect();
        assert!(
            rows[0].trim_end().ends_with("program2") && rows[1].trim_end().ends_with("program1")
        );
        view.handle(Key::Char('t'));
        let lines = draw(&mut view, 99, 24);
        assert!(
            lines
                .iter()
                .any(|l| l.text.trim_end().ends_with("`- program2"))
        );
    }

    #[test]
    fn only_changed_lines_are_written() {
        let a = vec![line("one", Style::Plain), line("two", Style::Plain)];
        let mut b = a.clone();
        assert_eq!(changes(&a, &b), "");
        b[1].text = "2".into();
        assert_eq!(changes(&a, &b), "\x1b[2;1H2\x1b[K");
        assert_eq!(bar("x", 50.0, "n", 11), "x [|||  ] n");
    }
}
