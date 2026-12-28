//! `sysinfo`, `temp` and `sensors`.

use fe_ulib::prelude::*;
use fe_ulib::sys::{self, SysInfo};
use fe_ulib::{env, fs, io, net, path};
use fe_util::args::Command;
use fe_util::config::Config;
use fe_util::text::size::human_size;
use fe_util::text::width::str_width;

use crate::common::{self, sanitize};

/// Thousandths of a degree as `48.7 C`.
pub fn celsius(milli: i32) -> String {
    let tenths = (i64::from(milli) + if milli < 0 { -50 } else { 50 }) / 100;
    let sign = if tenths < 0 { "-" } else { "" };
    let tenths = tenths.unsigned_abs();
    format!("{sign}{}.{} C", tenths / 10, tenths % 10)
}

/// The board named by a Raspberry Pi revision code, `None` for codes that do
/// not say.
fn board_name(code: u32) -> Option<String> {
    // Only codes of the new style (bit 23) carry their parts.
    if code & (1 << 23) == 0 {
        return None;
    }
    let model = match (code >> 4) & 0xFF {
        0x04 => "Raspberry Pi 2 Model B",
        0x08 => "Raspberry Pi 3 Model B",
        0x0d => "Raspberry Pi 3 Model B+",
        0x11 => "Raspberry Pi 4 Model B",
        0x13 => "Raspberry Pi 400",
        0x14 => "Raspberry Pi Compute Module 4",
        0x15 => "Raspberry Pi Compute Module 4S",
        0x17 => "Raspberry Pi 5",
        _ => return None,
    };
    let memory = match (code >> 20) & 7 {
        0 => "256 MiB",
        1 => "512 MiB",
        2 => "1 GiB",
        3 => "2 GiB",
        4 => "4 GiB",
        5 => "8 GiB",
        _ => "16 GiB",
    };
    Some(format!("{model} rev 1.{}, {memory}", code & 0xF))
}

/// What the firmware reports about power and heat.
fn throttle_text(bits: u32) -> String {
    let names = [
        (0, "under-voltage now"),
        (1, "clock limited now"),
        (2, "throttled now"),
        (3, "temperature limit active"),
        (16, "under-voltage has occurred"),
        (17, "clock was limited"),
        (18, "has been throttled"),
        (19, "temperature limit was reached"),
    ];
    let found: Vec<&str> = names
        .iter()
        .filter(|(bit, _)| bits & (1 << bit) != 0)
        .map(|&(_, name)| name)
        .collect();
    if found.is_empty() {
        "none".into()
    } else {
        found.join(", ")
    }
}

fn read_info(name: &str) -> Result<SysInfo, i32> {
    sys::info().map_err(|e| common::fail(name, "cannot read the system", e))
}

pub fn temp(args: &[String]) -> i32 {
    let command = Command::new("temp").about("Print the temperature of the processor.");
    if let Err(code) = common::parse(&command, args) {
        return code;
    }
    let info = match read_info("temp") {
        Ok(i) => i,
        Err(code) => return code,
    };
    if info.temp_milli_c == 0 {
        eprintln!("temp: the temperature is not available");
        return 1;
    }
    println!("{}", celsius(info.temp_milli_c));
    0
}

/// The lines of `sensors`.
fn sensor_lines(info: &SysInfo) -> Vec<String> {
    let temperature = if info.temp_milli_c == 0 {
        "not available".into()
    } else {
        celsius(info.temp_milli_c)
    };
    let mut lines = vec![format!("Temperature:  {temperature}")];
    if info.cpu_hz > 0 {
        lines.push(format!("Clock:        {} MHz", info.cpu_hz / 1_000_000));
    }
    // Without a board there is no firmware to report power problems.
    if info.board_revision != 0 {
        lines.push(format!("Power:        {}", throttle_text(info.throttled)));
    }
    lines
}

pub fn sensors(args: &[String]) -> i32 {
    let command = Command::new("sensors")
        .about("Print the temperature, the clock and power or heat problems.");
    if let Err(code) = common::parse(&command, args) {
        return code;
    }
    match read_info("sensors") {
        Ok(info) => {
            for line in sensor_lines(&info) {
                println!("{line}");
            }
            0
        }
        Err(code) => code,
    }
}

/// The mark of Ferrite: a ring seen at an angle with a wire through it.
const LOGO: &[&str] = &[
    r"                       //",
    r"        .-=======-.   //",
    r"     .=============. //",
    r"   .====-'     '-===//.",
    r"  ====            //====",
    r"  ===           //   ===",
    r"  ====        //    ====",
    r"   '====-.  //  .-====' ",
    r"     '====//=========' ",
    r"        //-=======-'",
    r"      //",
];

/// The logo with colours: the ring in the accent, the wire in copper.
fn coloured(line: &str) -> String {
    let mut out = String::new();
    let mut colour = "";
    for c in line.chars() {
        let want = match c {
            ' ' => colour,
            '/' => "\x1b[33m",
            _ => "\x1b[32m",
        };
        if want != colour {
            out.push_str(want);
            colour = want;
        }
        out.push(c);
    }
    if !colour.is_empty() {
        out.push_str("\x1b[0m");
    }
    out
}

/// Put the logo beside the facts when there is room, else above them.
fn layout(facts: &[(&str, String)], colour: bool, width: usize) -> Vec<String> {
    let logo_width = LOGO.iter().map(|l| str_width(l)).max().unwrap_or(0);
    let labels = facts.iter().map(|(l, _)| l.len()).max().unwrap_or(0);
    let texts: Vec<String> = facts
        .iter()
        .map(|(label, value)| {
            // The first fact is a title without a label.
            if label.is_empty() {
                value.clone()
            } else if colour {
                let fill = labels - label.len();
                format!("\x1b[1m{label}:\x1b[0m{:fill$} {value}", "")
            } else {
                format!("{:<w$} {value}", format!("{label}:"), w = labels + 1)
            }
        })
        .collect();
    let art = |l: &str| {
        if colour { coloured(l) } else { l.to_string() }
    };
    let longest = facts.iter().map(|(_, v)| str_width(v)).max().unwrap_or(0);
    if width < logo_width + 3 + labels + 2 + longest.min(30) {
        let mut out: Vec<String> = LOGO.iter().map(|l| art(l)).collect();
        out.push(String::new());
        out.extend(texts);
        return out;
    }
    (0..LOGO.len().max(texts.len()))
        .map(|i| {
            let left = LOGO.get(i).copied().unwrap_or("");
            let fill = logo_width - str_width(left);
            let right = texts.get(i).map_or("", String::as_str);
            format!("{}{:fill$}   {right}", art(left), "")
                .trim_end()
                .to_string()
        })
        .collect()
}

/// The theme of the desktop as the user's settings name it.
fn theme_of(text: &str) -> String {
    let config = Config::parse(text);
    let theme = sanitize(config.str_or("theme", "default"));
    match config.get("accent") {
        Some(accent) => format!("{theme}, {} accent", sanitize(accent)),
        None => theme,
    }
}

fn addresses() -> Vec<String> {
    net::interfaces()
        .unwrap_or_default()
        .iter()
        .filter(|i| i.flags & net::NETIF_LOOPBACK == 0 && i.flags & net::NETIF_UP != 0)
        .filter(|i| i.ip != [0; 4])
        .map(|i| {
            format!(
                "{}/{} ({})",
                net::Ipv4Addr::from(i.ip),
                i.prefix,
                sanitize(fe_ulib::abi::sys::text(&i.name))
            )
        })
        .collect()
}

fn facts(info: &SysInfo, uname: &sys::Uname) -> Vec<(&'static str, String)> {
    let user = env::var("USER")
        .unwrap_or_else(|_| common::Accounts::load().user(fe_ulib::process::getuid()));
    let mut facts = vec![
        (
            "",
            format!("{}@{}", sanitize(&user), sanitize(&uname.hostname)),
        ),
        ("System", sanitize(&uname.sysname)),
        (
            "Kernel",
            format!("{} {}", sanitize(&uname.release), sanitize(&uname.machine)),
        ),
        (
            "Uptime",
            crate::system::basic::uptime_text(info.uptime_ns / 1_000_000_000),
        ),
    ];
    if let Some(model) = board_name(info.board_revision) {
        let emulated = if info.flags & 1 != 0 {
            " (emulated)"
        } else {
            ""
        };
        facts.push(("Model", format!("{model}{emulated}")));
    }
    let mut processor = format!("{} cores", info.cpus);
    if info.cpu_hz > 0 {
        processor.push_str(&format!(" at {} MHz", info.cpu_hz / 1_000_000));
    }
    facts.push(("Processor", processor));
    if info.temp_milli_c != 0 {
        facts.push(("Temperature", celsius(info.temp_milli_c)));
    }
    let used = info.mem_total.saturating_sub(info.mem_free);
    facts.push((
        "Memory",
        format!(
            "{} used of {}",
            human_size(used),
            human_size(info.mem_total)
        ),
    ));
    let data = if fs::exists("/data") { "/data" } else { "/" };
    if let Some(space) = crate::system::storage::space(data) {
        facts.push(("Disk", format!("{space} on {data}")));
    }
    let address = addresses();
    facts.push((
        "Address",
        if address.is_empty() {
            "not connected".into()
        } else {
            address.join(", ")
        },
    ));
    if let Some(home) = env::home_dir() {
        let file = path::join(&home, ".config/appearance.conf");
        let text = fs::read_to_string(&file).unwrap_or_default();
        facts.push(("Theme", theme_of(&text)));
    }
    facts
}

pub fn sysinfo(args: &[String]) -> i32 {
    let command = Command::new("sysinfo").about("Show a summary of this system.");
    if let Err(code) = common::parse(&command, args) {
        return code;
    }
    let info = match read_info("sysinfo") {
        Ok(i) => i,
        Err(code) => return code,
    };
    let uname = match sys::uname() {
        Ok(u) => u,
        Err(e) => return common::fail("sysinfo", "cannot read the system", e),
    };
    let colour = io::stdout().is_terminal();
    let width = common::terminal_width().unwrap_or(80);
    for line in layout(&facts(&info, &uname), colour, width) {
        println!("{line}");
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temperatures() {
        assert_eq!(celsius(48_700), "48.7 C");
        assert_eq!(celsius(48_749), "48.7 C");
        assert_eq!(celsius(-500), "-0.5 C");
        assert_eq!(celsius(100_000), "100.0 C");
    }

    #[test]
    fn board_codes() {
        assert_eq!(
            board_name(0xb03115).unwrap(),
            "Raspberry Pi 4 Model B rev 1.5, 2 GiB"
        );
        assert_eq!(
            board_name(0xd03114).unwrap(),
            "Raspberry Pi 4 Model B rev 1.4, 8 GiB"
        );
        assert_eq!(board_name(0x000e), None, "old style code");
        assert_eq!(board_name(0), None);
    }

    #[test]
    fn power_problems() {
        assert_eq!(throttle_text(0), "none");
        assert_eq!(
            throttle_text(0x50001),
            "under-voltage now, under-voltage has occurred, has been throttled"
        );
        let mut info = SysInfo::default();
        assert_eq!(sensor_lines(&info), ["Temperature:  not available"]);
        info.board_revision = 0xb03115;
        info.temp_milli_c = 50_000;
        assert_eq!(sensor_lines(&info)[1], "Power:        none");
    }

    #[test]
    fn the_summary_fits_the_screen() {
        let facts = [("", "a@b".to_string()), ("System", "Ferrite".to_string())];
        let wide = layout(&facts, false, 80);
        assert_eq!(wide.len(), LOGO.len());
        assert!(wide[0].ends_with("a@b") && wide[1].ends_with("System: Ferrite"));
        let narrow = layout(&facts, false, 40);
        assert_eq!(narrow.len(), LOGO.len() + 1 + facts.len());
        assert!(narrow.iter().all(|l| str_width(l) <= 40));
        assert!(coloured(LOGO[0]).contains("\x1b[33m//"));
    }

    #[test]
    fn the_theme_comes_from_the_settings() {
        assert_eq!(theme_of(""), "default");
        assert_eq!(
            theme_of("theme = basalt\naccent = cobalt\n"),
            "basalt, cobalt accent"
        );
    }
}
