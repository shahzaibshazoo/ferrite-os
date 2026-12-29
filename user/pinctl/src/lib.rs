//! Hardware pin and bus CLI logic (`gpio`, `i2c`, `spi`, `pwm`).
#![no_std]

extern crate alloc;

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use fe_abi::pins::{
    GPIO_EDGE_BOTH, GPIO_EDGE_NONE, GPIO_FUNC_INPUT, GPIO_FUNC_OUTPUT, GPIO_PULL_NONE, GpioConfig,
    PwmConfig, SpiConfig,
};
use fe_pins::{
    HEADER_PINS, HeaderPinKind, PinTransport, edge_name, func_name, gpio_to_header_pin, i2c_scan,
    owner_label_str, parse_edge, parse_func, parse_pin_spec, parse_pull, pull_name,
    pwm_config_from_freq_duty,
};

pub const APPLET_NAMES: &[&str] = &["gpio", "i2c", "spi", "pwm"];

/// Result of running one applet command, returning exit code and text streams.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CmdResult {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl CmdResult {
    fn ok(stdout: String) -> Self {
        Self {
            code: 0,
            stdout,
            stderr: String::new(),
        }
    }
    fn err(code: i32, stderr: String) -> Self {
        Self {
            code,
            stdout: String::new(),
            stderr,
        }
    }
}

pub fn dispatch(name: &str, args: &[String], transport: &dyn PinTransport) -> CmdResult {
    match name {
        "gpio" => run_gpio(args, transport),
        "i2c" => run_i2c(args, transport),
        "spi" => run_spi(args, transport),
        "pwm" => run_pwm(args, transport),
        _ => CmdResult::err(
            2,
            format!("pinctl: unknown command '{name}' (try --list)\n"),
        ),
    }
}

fn parse_hex_byte(s: &str) -> Result<u8, ()> {
    let trimmed = s.trim();
    let hex = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);
    u8::from_str_radix(hex, 16).map_err(|_| ())
}

fn run_gpio(args: &[String], transport: &dyn PinTransport) -> CmdResult {
    if args.is_empty() || args[0] == "-h" || args[0] == "--help" {
        return CmdResult::ok(
            "Usage:\n  gpio status|list\n  gpio read <pin>\n  gpio write <pin> <0|1|low|high>\n  gpio mode <pin> <in|out|alt0..alt5> [--pull none|up|down]\n  gpio watch <pin> [--edge rising|falling|both] [--count N]\n"
                .to_string(),
        );
    }

    match args[0].as_str() {
        "status" | "list" => {
            let snap = match transport.gpio_snapshot() {
                Ok(s) => s,
                Err(e) => return CmdResult::err(1, format!("gpio: {e}\n")),
            };
            let mut out = String::from("PHYS  BCM    FUNC  PULL  LVL  EDGE     OWNER\n");
            for hp in &HEADER_PINS {
                if let HeaderPinKind::Gpio(bcm) = hp.kind {
                    let info = &snap[usize::from(bcm)];
                    let owner = if info.owner_pid == 0 {
                        String::from("-")
                    } else {
                        let lbl = owner_label_str(info);
                        if lbl.is_empty() {
                            format!("pid {}", info.owner_pid)
                        } else {
                            format!("{} (pid {})", lbl, info.owner_pid)
                        }
                    };
                    out.push_str(&format!(
                        "{:>4}  GPIO{:<2} {:<4}  {:<4}  {:<3}  {:<7}  {}\n",
                        hp.physical,
                        bcm,
                        func_name(u32::from(info.function)),
                        pull_name(u32::from(info.pull)),
                        info.level,
                        edge_name(u32::from(info.edge)),
                        owner
                    ));
                }
            }
            CmdResult::ok(out)
        }
        "read" => {
            if args.len() != 2 {
                return CmdResult::err(2, "Usage: gpio read <pin>\n".to_string());
            }
            let pin = match parse_pin_spec(&args[1]) {
                Ok(p) => p,
                Err(_) => return CmdResult::err(2, format!("gpio: invalid pin '{}'\n", args[1])),
            };
            match transport.gpio_read(pin) {
                Ok(v) => CmdResult::ok(format!("{}\n", u8::from(v))),
                Err(e) => CmdResult::err(1, format!("gpio: {e}\n")),
            }
        }
        "write" => {
            if args.len() != 3 {
                return CmdResult::err(2, "Usage: gpio write <pin> <0|1|low|high>\n".to_string());
            }
            let pin = match parse_pin_spec(&args[1]) {
                Ok(p) => p,
                Err(_) => return CmdResult::err(2, format!("gpio: invalid pin '{}'\n", args[1])),
            };
            let high = match args[2].to_ascii_lowercase().as_str() {
                "1" | "high" | "on" | "true" => true,
                "0" | "low" | "off" | "false" => false,
                _ => return CmdResult::err(2, format!("gpio: invalid level '{}'\n", args[2])),
            };
            if let Err(e) = transport.gpio_claim(pin, "gpio-cli") {
                return CmdResult::err(1, format!("gpio: claim GPIO{pin}: {e}\n"));
            }
            let cfg_res = transport.gpio_configure(GpioConfig {
                pin: u32::from(pin),
                function: GPIO_FUNC_OUTPUT,
                pull: GPIO_PULL_NONE,
                edge: GPIO_EDGE_NONE,
                initial_level: u32::from(high),
            });
            let write_res = cfg_res.and_then(|()| transport.gpio_write(pin, high));
            let _ = transport.gpio_release(pin);
            match write_res {
                Ok(()) => CmdResult::ok(format!(
                    "GPIO{} (pin {}) <- {}\n",
                    pin,
                    gpio_to_header_pin(pin).unwrap_or(0),
                    u8::from(high)
                )),
                Err(e) => CmdResult::err(1, format!("gpio: {e}\n")),
            }
        }
        "mode" => {
            if args.len() < 3 {
                return CmdResult::err(
                    2,
                    "Usage: gpio mode <pin> <in|out|alt0..alt5> [--pull none|up|down]\n"
                        .to_string(),
                );
            }
            let pin = match parse_pin_spec(&args[1]) {
                Ok(p) => p,
                Err(_) => return CmdResult::err(2, format!("gpio: invalid pin '{}'\n", args[1])),
            };
            let func = match parse_func(&args[2]) {
                Ok(f) => f,
                Err(_) => return CmdResult::err(2, format!("gpio: invalid mode '{}'\n", args[2])),
            };
            let mut pull = GPIO_PULL_NONE;
            let mut i = 3;
            while i < args.len() {
                if args[i] == "--pull" && i + 1 < args.len() {
                    pull = match parse_pull(&args[i + 1]) {
                        Ok(p) => p,
                        Err(_) => {
                            return CmdResult::err(
                                2,
                                format!("gpio: invalid pull '{}'\n", args[i + 1]),
                            );
                        }
                    };
                    i += 2;
                } else {
                    return CmdResult::err(2, format!("gpio: unknown option '{}'\n", args[i]));
                }
            }
            if let Err(e) = transport.gpio_claim(pin, "gpio-cli") {
                return CmdResult::err(1, format!("gpio: claim GPIO{pin}: {e}\n"));
            }
            let res = transport.gpio_configure(GpioConfig {
                pin: u32::from(pin),
                function: func,
                pull,
                edge: GPIO_EDGE_NONE,
                initial_level: 0,
            });
            let _ = transport.gpio_release(pin);
            match res {
                Ok(()) => CmdResult::ok(format!(
                    "GPIO{}: {} pull={}\n",
                    pin,
                    func_name(func),
                    pull_name(pull)
                )),
                Err(e) => CmdResult::err(1, format!("gpio: {e}\n")),
            }
        }
        "watch" => {
            if args.len() < 2 {
                return CmdResult::err(
                    2,
                    "Usage: gpio watch <pin> [--edge rising|falling|both] [--count N]\n"
                        .to_string(),
                );
            }
            let pin = match parse_pin_spec(&args[1]) {
                Ok(p) => p,
                Err(_) => return CmdResult::err(2, format!("gpio: invalid pin '{}'\n", args[1])),
            };
            let mut edge = GPIO_EDGE_BOTH;
            let mut count: usize = 1;
            let mut i = 2;
            while i < args.len() {
                if args[i] == "--edge" && i + 1 < args.len() {
                    edge = match parse_edge(&args[i + 1]) {
                        Ok(e) => e,
                        Err(_) => {
                            return CmdResult::err(
                                2,
                                format!("gpio: invalid edge '{}'\n", args[i + 1]),
                            );
                        }
                    };
                    i += 2;
                } else if args[i] == "--count" && i + 1 < args.len() {
                    count = match args[i + 1].parse() {
                        Ok(n) if n > 0 => n,
                        _ => {
                            return CmdResult::err(
                                2,
                                format!("gpio: invalid count '{}'\n", args[i + 1]),
                            );
                        }
                    };
                    i += 2;
                } else {
                    return CmdResult::err(2, format!("gpio: unknown option '{}'\n", args[i]));
                }
            }
            if let Err(e) = transport.gpio_claim(pin, "gpio-watch") {
                return CmdResult::err(1, format!("gpio: claim GPIO{pin}: {e}\n"));
            }
            if let Err(e) = transport.gpio_configure(GpioConfig {
                pin: u32::from(pin),
                function: GPIO_FUNC_INPUT,
                pull: GPIO_PULL_NONE,
                edge,
                initial_level: 0,
            }) {
                let _ = transport.gpio_release(pin);
                return CmdResult::err(1, format!("gpio: {e}\n"));
            }
            let mut out = String::new();
            for _ in 0..count {
                match transport.gpio_read_event() {
                    Ok(ev) => {
                        out.push_str(&format!(
                            "GPIO{} {} @{}\n",
                            ev.pin,
                            edge_name(ev.edge),
                            ev.timestamp_ns
                        ));
                    }
                    Err(e) => {
                        let _ = transport.gpio_release(pin);
                        return CmdResult::err(1, format!("gpio: {e}\n"));
                    }
                }
            }
            let _ = transport.gpio_release(pin);
            CmdResult::ok(out)
        }
        other => CmdResult::err(2, format!("gpio: unknown subcommand '{other}'\n")),
    }
}

fn run_i2c(args: &[String], transport: &dyn PinTransport) -> CmdResult {
    if args.is_empty() || args[0] == "-h" || args[0] == "--help" {
        return CmdResult::ok(
            "Usage:\n  i2c detect [--speed HZ]\n  i2c read <addr> <len> [--reg BYTE] [--speed HZ]\n  i2c write <addr> <hex-byte>... [--speed HZ]\n"
                .to_string(),
        );
    }

    // Optional --speed HZ anywhere after subcommand
    let mut filtered = Vec::new();
    let mut speed: Option<u32> = None;
    let mut i = 1;
    while i < args.len() {
        if args[i] == "--speed" && i + 1 < args.len() {
            speed = match args[i + 1].parse() {
                Ok(v) => Some(v),
                Err(_) => {
                    return CmdResult::err(2, format!("i2c: invalid speed '{}'\n", args[i + 1]));
                }
            };
            i += 2;
        } else {
            filtered.push(args[i].clone());
            i += 1;
        }
    }
    if let Some(hz) = speed
        && let Err(e) = transport.i2c_set_speed(hz)
    {
        return CmdResult::err(1, format!("i2c: set speed {hz}: {e}\n"));
    }

    match args[0].as_str() {
        "detect" | "scan" => {
            let found = match i2c_scan(transport) {
                Ok(f) => f,
                Err(e) => return CmdResult::err(1, format!("i2c: {e}\n")),
            };
            let mut out = String::from("     0  1  2  3  4  5  6  7  8  9  a  b  c  d  e  f\n");
            for row in 0u8..8 {
                out.push_str(&format!("{:02x}:", row * 16));
                for col in 0u8..16 {
                    let addr = row * 16 + col;
                    if !(0x03..=0x77).contains(&addr) {
                        out.push_str("   ");
                    } else if found.contains(&addr) {
                        out.push_str(&format!(" {:02x}", addr));
                    } else {
                        out.push_str(" --");
                    }
                }
                out.push('\n');
            }
            CmdResult::ok(out)
        }
        "read" => {
            if filtered.len() < 2 {
                return CmdResult::err(
                    2,
                    "Usage: i2c read <addr> <len> [--reg BYTE]\n".to_string(),
                );
            }
            let addr = match parse_hex_byte(&filtered[0]) {
                Ok(a) => a,
                Err(()) => {
                    return CmdResult::err(2, format!("i2c: invalid address '{}'\n", filtered[0]));
                }
            };
            let len: usize = match filtered[1].parse() {
                Ok(n) if n > 0 => n,
                _ => return CmdResult::err(2, format!("i2c: invalid length '{}'\n", filtered[1])),
            };
            let mut tx = Vec::new();
            let mut j = 2;
            while j < filtered.len() {
                if filtered[j] == "--reg" && j + 1 < filtered.len() {
                    match parse_hex_byte(&filtered[j + 1]) {
                        Ok(r) => tx.push(r),
                        Err(()) => {
                            return CmdResult::err(
                                2,
                                format!("i2c: invalid reg '{}'\n", filtered[j + 1]),
                            );
                        }
                    }
                    j += 2;
                } else {
                    return CmdResult::err(2, format!("i2c: unknown option '{}'\n", filtered[j]));
                }
            }
            let mut rx = vec![0u8; len];
            match transport.i2c_transfer(addr, &tx, &mut rx) {
                Ok(()) => {
                    let hex: Vec<String> = rx.iter().map(|b| format!("{b:02x}")).collect();
                    CmdResult::ok(format!("{}\n", hex.join(" ")))
                }
                Err(e) => CmdResult::err(1, format!("i2c: {e}\n")),
            }
        }
        "write" => {
            if filtered.len() < 2 {
                return CmdResult::err(2, "Usage: i2c write <addr> <hex-byte>...\n".to_string());
            }
            let addr = match parse_hex_byte(&filtered[0]) {
                Ok(a) => a,
                Err(()) => {
                    return CmdResult::err(2, format!("i2c: invalid address '{}'\n", filtered[0]));
                }
            };
            let mut tx = Vec::new();
            for tok in &filtered[1..] {
                match parse_hex_byte(tok) {
                    Ok(b) => tx.push(b),
                    Err(()) => return CmdResult::err(2, format!("i2c: invalid byte '{tok}'\n")),
                }
            }
            match transport.i2c_transfer(addr, &tx, &mut []) {
                Ok(()) => CmdResult::ok(format!("wrote {} bytes to 0x{addr:02x}\n", tx.len())),
                Err(e) => CmdResult::err(1, format!("i2c: {e}\n")),
            }
        }
        other => CmdResult::err(2, format!("i2c: unknown subcommand '{other}'\n")),
    }
}

fn run_spi(args: &[String], transport: &dyn PinTransport) -> CmdResult {
    if args.is_empty() || args[0] == "-h" || args[0] == "--help" {
        return CmdResult::ok(
            "Usage:\n  spi xfer <hex-byte>... [--speed HZ] [--mode 0..3] [--cs 0|1]\n".to_string(),
        );
    }
    if args[0] != "xfer" && args[0] != "transfer" {
        return CmdResult::err(2, format!("spi: unknown subcommand '{}'\n", args[0]));
    }
    let mut cfg = SpiConfig {
        speed_hz: 1_000_000,
        mode: 0,
        cs: 0,
        bits_per_word: 8,
        _pad: 0,
        flags: 0,
        _reserved: 0,
    };
    let mut tx = Vec::new();
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--speed" if i + 1 < args.len() => {
                cfg.speed_hz = match args[i + 1].parse() {
                    Ok(v) => v,
                    Err(_) => {
                        return CmdResult::err(
                            2,
                            format!("spi: invalid speed '{}'\n", args[i + 1]),
                        );
                    }
                };
                i += 2;
            }
            "--mode" if i + 1 < args.len() => {
                cfg.mode = match args[i + 1].parse() {
                    Ok(v) => v,
                    Err(_) => {
                        return CmdResult::err(2, format!("spi: invalid mode '{}'\n", args[i + 1]));
                    }
                };
                i += 2;
            }
            "--cs" if i + 1 < args.len() => {
                cfg.cs = match args[i + 1].parse() {
                    Ok(v) => v,
                    Err(_) => {
                        return CmdResult::err(2, format!("spi: invalid cs '{}'\n", args[i + 1]));
                    }
                };
                i += 2;
            }
            tok => match parse_hex_byte(tok) {
                Ok(b) => {
                    tx.push(b);
                    i += 1;
                }
                Err(()) => return CmdResult::err(2, format!("spi: invalid byte '{tok}'\n")),
            },
        }
    }
    if tx.is_empty() {
        return CmdResult::err(
            2,
            "spi: provide at least one hex byte to transfer\n".to_string(),
        );
    }
    if let Err(e) = transport.spi_configure(cfg) {
        return CmdResult::err(1, format!("spi: configure: {e}\n"));
    }
    let mut rx = vec![0u8; tx.len()];
    match transport.spi_transfer(&tx, &mut rx) {
        Ok(()) => {
            let hex: Vec<String> = rx.iter().map(|b| format!("{b:02x}")).collect();
            CmdResult::ok(format!("{}\n", hex.join(" ")))
        }
        Err(e) => CmdResult::err(1, format!("spi: {e}\n")),
    }
}

fn run_pwm(args: &[String], transport: &dyn PinTransport) -> CmdResult {
    if args.is_empty() || args[0] == "-h" || args[0] == "--help" {
        return CmdResult::ok(
            "Usage:\n  pwm status [0|1]\n  pwm set <0|1> --freq <HZ> --duty <PCT>\n  pwm set <0|1> --period-ns <NS> --duty-ns <NS>\n  pwm off <0|1>\n"
                .to_string(),
        );
    }
    match args[0].as_str() {
        "status" => {
            let channels: Vec<u32> = if args.len() >= 2 {
                match args[1].parse() {
                    Ok(c) => vec![c],
                    Err(_) => {
                        return CmdResult::err(2, format!("pwm: invalid channel '{}'\n", args[1]));
                    }
                }
            } else {
                vec![0, 1]
            };
            let mut out = String::from("CH  STATE  PERIOD_NS    DUTY_NS\n");
            for ch in channels {
                match transport.pwm_status(ch) {
                    Ok(st) => {
                        let label = if st.enabled != 0 { "on" } else { "off" };
                        out.push_str(&format!(
                            "{:<2}  {:<5}  {:<11}  {}\n",
                            st.channel, label, st.period_ns, st.duty_ns
                        ));
                    }
                    Err(e) => return CmdResult::err(1, format!("pwm: {e}\n")),
                }
            }
            CmdResult::ok(out)
        }
        "off" => {
            if args.len() != 2 {
                return CmdResult::err(2, "Usage: pwm off <0|1>\n".to_string());
            }
            let ch: u32 = match args[1].parse() {
                Ok(c) => c,
                Err(_) => {
                    return CmdResult::err(2, format!("pwm: invalid channel '{}'\n", args[1]));
                }
            };
            let cfg = PwmConfig {
                channel: ch,
                enabled: 0,
                period_ns: 0,
                duty_ns: 0,
            };
            match transport.pwm_configure(cfg) {
                Ok(()) => CmdResult::ok(format!("pwm{ch}: off\n")),
                Err(e) => CmdResult::err(1, format!("pwm: {e}\n")),
            }
        }
        "set" => {
            if args.len() < 4 {
                return CmdResult::err(
                    2,
                    "Usage: pwm set <0|1> --freq <HZ> --duty <PCT> | --period-ns <NS> --duty-ns <NS>\n"
                        .to_string(),
                );
            }
            let ch: u32 = match args[1].parse() {
                Ok(c) => c,
                Err(_) => {
                    return CmdResult::err(2, format!("pwm: invalid channel '{}'\n", args[1]));
                }
            };
            let mut freq: Option<u32> = None;
            let mut duty_pct: Option<f32> = None;
            let mut period_ns: Option<u64> = None;
            let mut duty_ns: Option<u64> = None;
            let mut i = 2;
            while i < args.len() {
                match args[i].as_str() {
                    "--freq" if i + 1 < args.len() => {
                        freq = args[i + 1].parse().ok();
                        if freq.is_none() {
                            return CmdResult::err(
                                2,
                                format!("pwm: invalid freq '{}'\n", args[i + 1]),
                            );
                        }
                        i += 2;
                    }
                    "--duty" if i + 1 < args.len() => {
                        duty_pct = args[i + 1].parse().ok();
                        if duty_pct.is_none() {
                            return CmdResult::err(
                                2,
                                format!("pwm: invalid duty '{}'\n", args[i + 1]),
                            );
                        }
                        i += 2;
                    }
                    "--period-ns" if i + 1 < args.len() => {
                        period_ns = args[i + 1].parse().ok();
                        if period_ns.is_none() {
                            return CmdResult::err(
                                2,
                                format!("pwm: invalid period-ns '{}'\n", args[i + 1]),
                            );
                        }
                        i += 2;
                    }
                    "--duty-ns" if i + 1 < args.len() => {
                        duty_ns = args[i + 1].parse().ok();
                        if duty_ns.is_none() {
                            return CmdResult::err(
                                2,
                                format!("pwm: invalid duty-ns '{}'\n", args[i + 1]),
                            );
                        }
                        i += 2;
                    }
                    other => return CmdResult::err(2, format!("pwm: unknown option '{other}'\n")),
                }
            }
            let cfg = if let (Some(f), Some(d)) = (freq, duty_pct) {
                match pwm_config_from_freq_duty(ch, f, d) {
                    Ok(c) => c,
                    Err(e) => return CmdResult::err(2, format!("pwm: {e}\n")),
                }
            } else if let (Some(p), Some(d)) = (period_ns, duty_ns) {
                PwmConfig {
                    channel: ch,
                    enabled: 1,
                    period_ns: p,
                    duty_ns: d,
                }
            } else {
                return CmdResult::err(
                    2,
                    "pwm: specify --freq and --duty, or --period-ns and --duty-ns\n".to_string(),
                );
            };
            match transport.pwm_configure(cfg) {
                Ok(()) => CmdResult::ok(format!(
                    "pwm{}: period={}ns duty={}ns\n",
                    ch, cfg.period_ns, cfg.duty_ns
                )),
                Err(e) => CmdResult::err(1, format!("pwm: {e}\n")),
            }
        }
        other => CmdResult::err(2, format!("pwm: unknown subcommand '{other}'\n")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fe_abi::pins::{GPIO_EDGE_RISING, GpioEvent};
    use fe_pins::MockPinTransport;

    fn sv(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn gpio_cli_status_write_read_watch() {
        let mock = MockPinTransport::new();
        let st = dispatch("gpio", &sv(&["status"]), &mock);
        assert_eq!(st.code, 0);
        assert!(st.stdout.contains("GPIO17"));

        let w = dispatch("gpio", &sv(&["write", "pin11", "high"]), &mock);
        assert_eq!(w.code, 0);
        assert!(w.stdout.contains("GPIO17 (pin 11) <- 1"));

        let r = dispatch("gpio", &sv(&["read", "17"]), &mock);
        assert_eq!(r.code, 0);
        assert_eq!(r.stdout.trim(), "1");

        let bad = dispatch("gpio", &sv(&["read", "28"]), &mock);
        assert_eq!(bad.code, 2);

        mock.push_event(GpioEvent {
            timestamp_ns: 999,
            pin: 17,
            edge: GPIO_EDGE_RISING,
        });
        let ev = dispatch(
            "gpio",
            &sv(&["watch", "17", "--edge", "rising", "--count", "1"]),
            &mock,
        );
        assert_eq!(ev.code, 0);
        assert!(ev.stdout.contains("GPIO17 rising @999"));
    }

    #[test]
    fn i2c_spi_pwm_cli_end_to_end() {
        let mock = MockPinTransport::new();
        mock.add_i2c_device(0x48, &[0xDE, 0xAD]);
        let det = dispatch("i2c", &sv(&["detect", "--speed", "400000"]), &mock);
        assert_eq!(det.code, 0);
        assert!(det.stdout.contains(" 48"));
        assert_eq!(mock.i2c_speed_hz(), 400_000);

        let rd = dispatch("i2c", &sv(&["read", "0x48", "2", "--reg", "0x01"]), &mock);
        assert_eq!(rd.code, 0);
        assert_eq!(rd.stdout.trim(), "de ad");

        let wr = dispatch("i2c", &sv(&["write", "0x48", "0x02", "0xff"]), &mock);
        assert_eq!(wr.code, 0);
        assert!(wr.stdout.contains("wrote 2 bytes"));

        mock.set_spi_xor_mask(0x0F);
        let sp = dispatch(
            "spi",
            &sv(&[
                "xfer", "0x10", "0x20", "--speed", "2000000", "--mode", "2", "--cs", "1",
            ]),
            &mock,
        );
        assert_eq!(sp.code, 0);
        assert_eq!(sp.stdout.trim(), "1f 2f");

        let ps = dispatch(
            "pwm",
            &sv(&["set", "0", "--freq", "50", "--duty", "7.5"]),
            &mock,
        );
        assert_eq!(ps.code, 0);
        assert!(ps.stdout.contains("period=20000000ns duty=1500000ns"));

        let pst = dispatch("pwm", &sv(&["status", "0"]), &mock);
        assert_eq!(pst.code, 0);
        assert!(pst.stdout.contains("on"));

        let poff = dispatch("pwm", &sv(&["off", "0"]), &mock);
        assert_eq!(poff.code, 0);
        assert_eq!(mock.pwm_status(0).unwrap().enabled, 0);
    }
}
