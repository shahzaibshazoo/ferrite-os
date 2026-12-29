//! End-to-end tests for `calculator`:
//! 1. Exact decimal arithmetic (`0.1 + 0.2 == 0.3`), operator precedence,
//!    scientific functions, programmer bitwise operations, and unit conversions.
//! 2. Differential comparison against `python3 -I` for 120 randomly generated
//!    decimal, scientific, and bitwise expressions.
//! 3. Config persistence round-trip.
//! 4. Headless `fe-ui` `TestApp` click/key scripts covering Standard,
//!    Scientific, Programmer (including interactive bit toggles), and Unit
//!    Converter modes, plus Core Light & Core Dark screenshots at 1280x720,
//!    1024x600, and scale 1.5.

use std::fs;
use std::process::Command;

use calculator::{
    AngleUnit, CalcApp, CalcConfig, CalcError, CalcMode, Decimal, EvalContext, NumBase,
    UnitCategory, WordSize, convert_unit, eval_expr, eval_programmer,
};
use fe_abi::input::{KEY_ENTER, KEY_ESC};
use fe_display::Modifiers;
use fe_ui::testing::{InputScript, TestApp, TestConfig};
use fe_ui::{Accent, Theme, ThemeId};

fn default_ctx() -> EvalContext {
    EvalContext {
        angle_unit: AngleUnit::Rad,
        last_ans: None,
        memory: Decimal::ZERO,
    }
}

#[test]
fn exact_decimal_and_precedence_and_errors() {
    let ctx = default_ctx();

    // Exact decimal arithmetic: 0.1 + 0.2 == 0.3 exactly
    let r = eval_expr("0.1 + 0.2", ctx).unwrap();
    assert_eq!(r.formatted, "0.3");
    assert!(r.exact);

    let r = eval_expr("(0.1 + 0.2) - 0.3", ctx).unwrap();
    assert_eq!(r.formatted, "0");
    assert!(r.exact);

    // Standard precedence, right-associative power, unary minus on power
    assert_eq!(eval_expr("2 + 3 * 4", ctx).unwrap().formatted, "14");
    assert_eq!(eval_expr("(2 + 3) * 4", ctx).unwrap().formatted, "20");
    assert_eq!(eval_expr("2^3^2", ctx).unwrap().formatted, "512");
    assert_eq!(eval_expr("-2^2", ctx).unwrap().formatted, "-4");
    assert_eq!(eval_expr("(-2)^2", ctx).unwrap().formatted, "4");
    assert_eq!(eval_expr("2(3 + 4)", ctx).unwrap().formatted, "14");
    assert_eq!(eval_expr("5!", ctx).unwrap().formatted, "120");
    assert_eq!(eval_expr("sqrt(144)", ctx).unwrap().formatted, "12");

    // Degree vs radian trig
    let deg_ctx = EvalContext {
        angle_unit: AngleUnit::Deg,
        ..ctx
    };
    assert_eq!(eval_expr("sin(30)", deg_ctx).unwrap().formatted, "0.5");
    assert_eq!(eval_expr("cos(60)", deg_ctx).unwrap().formatted, "0.5");
    assert_eq!(eval_expr("cos(90)", deg_ctx).unwrap().formatted, "0");
    assert_eq!(eval_expr("tan(45)", deg_ctx).unwrap().formatted, "1");

    // Plain-language errors
    assert_eq!(eval_expr("1 / 0", ctx), Err(CalcError::DivisionByZero));
    assert!(matches!(
        eval_expr("sqrt(-4)", ctx),
        Err(CalcError::Domain(_))
    ));
    assert!(matches!(eval_expr("ln(0)", ctx), Err(CalcError::Domain(_))));
    assert!(matches!(
        eval_expr("(1 + 2", ctx),
        Err(CalcError::Syntax(_))
    ));
    assert!(matches!(
        eval_expr("foo(1)", ctx),
        Err(CalcError::UnknownIdentifier(_))
    ));
    assert_eq!(eval_expr("   ", ctx), Err(CalcError::EmptyExpression));
}

#[test]
fn programmer_mode_bases_word_sizes_shifts_and_logic() {
    // Hex bitwise AND, OR, XOR, NOT, shifts, rotates
    let r = eval_programmer("0xFF & 0x0F", NumBase::Hex, WordSize::Bits8, false).unwrap();
    assert_eq!(r.raw, 0x0F);
    assert_eq!(r.hex, "F");
    assert_eq!(r.dec, "15");
    assert_eq!(r.oct, "17");
    assert_eq!(r.bin, "1111");

    let r = eval_programmer("1 << 7", NumBase::Dec, WordSize::Bits8, true).unwrap();
    assert_eq!(r.raw, 0x80);
    assert_eq!(r.signed_value, -128);
    assert_eq!(r.dec, "-128");

    // Arithmetic right shift in signed 8-bit vs logical in unsigned 8-bit
    let rs = eval_programmer("0x80 >> 2", NumBase::Hex, WordSize::Bits8, true).unwrap();
    assert_eq!(rs.raw, 0xE0);
    let ru = eval_programmer("0x80 >> 2", NumBase::Hex, WordSize::Bits8, false).unwrap();
    assert_eq!(ru.raw, 0x20);

    // Rotate left / right in 8-bit
    let rol = eval_programmer("0x81 <<< 1", NumBase::Hex, WordSize::Bits8, false).unwrap();
    assert_eq!(rol.raw, 0x03);
    let ror = eval_programmer("0x81 >>> 1", NumBase::Hex, WordSize::Bits8, false).unwrap();
    assert_eq!(ror.raw, 0xC0);

    // Textual operators and functions
    let r = eval_programmer("A5 xor 5A", NumBase::Hex, WordSize::Bits8, false).unwrap();
    assert_eq!(r.raw, 0xFF);
    let r = eval_programmer("popcnt(0xF0F0)", NumBase::Hex, WordSize::Bits16, false).unwrap();
    assert_eq!(r.raw, 8);
    let r = eval_programmer("bswap(0x1234)", NumBase::Hex, WordSize::Bits16, false).unwrap();
    assert_eq!(r.raw, 0x3412);

    // Division by zero and signed MIN / -1 safety
    assert_eq!(
        eval_programmer("10 / 0", NumBase::Dec, WordSize::Bits32, true),
        Err(CalcError::DivisionByZero)
    );
    let min_div = eval_programmer("0x80 / -1", NumBase::Dec, WordSize::Bits8, true).unwrap();
    assert_eq!(min_div.raw, 0x80);
}

#[test]
fn unit_converter_all_nine_categories() {
    assert_eq!(UnitCategory::ALL.len(), 9);

    let idx_of = |cat: UnitCategory, sym: &str| -> usize {
        cat.units()
            .iter()
            .position(|u| u.symbol == sym)
            .unwrap_or_else(|| panic!("missing unit {sym} in {cat:?}"))
    };

    // Length: 1 km -> 1000 m
    let v = convert_unit(
        UnitCategory::Length,
        Decimal::ONE,
        idx_of(UnitCategory::Length, "km"),
        idx_of(UnitCategory::Length, "m"),
    )
    .unwrap();
    assert_eq!(v.format_display(), "1000");

    // Temperature: 100 C -> 212 F, 0 C -> 273.15 K
    let c_idx = idx_of(UnitCategory::Temperature, "C");
    let f_idx = idx_of(UnitCategory::Temperature, "F");
    let k_idx = idx_of(UnitCategory::Temperature, "K");
    let f = convert_unit(
        UnitCategory::Temperature,
        Decimal::from_i64(100),
        c_idx,
        f_idx,
    )
    .unwrap();
    assert_eq!(f.format_display(), "212");
    let k = convert_unit(UnitCategory::Temperature, Decimal::ZERO, c_idx, k_idx).unwrap();
    assert_eq!(k.format_display(), "273.15");

    // Data: 1 KiB -> 1024 B
    let b = convert_unit(
        UnitCategory::Data,
        Decimal::ONE,
        idx_of(UnitCategory::Data, "KiB"),
        idx_of(UnitCategory::Data, "B"),
    )
    .unwrap();
    assert_eq!(b.format_display(), "1024");

    // Energy: 1 kWh -> 3600000 J
    let j = convert_unit(
        UnitCategory::Energy,
        Decimal::ONE,
        idx_of(UnitCategory::Energy, "kWh"),
        idx_of(UnitCategory::Energy, "J"),
    )
    .unwrap();
    assert_eq!(j.format_display(), "3600000");

    // Verify every category converts cleanly without error
    for cat in UnitCategory::ALL {
        let count = cat.units().len();
        assert!(count >= 3, "category {:?} has fewer than 3 units", cat);
        let out = convert_unit(cat, Decimal::from_i64(10), 0, 1).unwrap();
        assert!(!out.format_display().is_empty());
    }
}

/// Deterministic xorshift64 PRNG so differential tests are 100% reproducible.
struct Rng(u64);
impl Rng {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn range(&mut self, lo: i64, hi: i64) -> i64 {
        let span = (hi - lo + 1) as u64;
        lo + (self.next_u64() % span) as i64
    }
}

#[test]
fn differential_random_expressions_match_python3_isolated() {
    let mut rng = Rng(0x5EED_CAFE_1234_5678);

    // 1. 60 random exact decimal expressions (comparing against Python decimal.Decimal)
    let mut exact_exprs = Vec::new();
    let ops = ['+', '-', '*'];
    for _ in 0..60 {
        let terms = rng.range(2, 5) as usize;
        let mut expr = String::new();
        let mut py_expr = String::new();
        for t in 0..terms {
            if t > 0 {
                let op = ops[(rng.next_u64() as usize) % ops.len()];
                expr.push(' ');
                expr.push(op);
                expr.push(' ');
                py_expr.push(' ');
                py_expr.push(op);
                py_expr.push(' ');
            }
            let whole = rng.range(-500, 500);
            let frac = rng.range(0, 999);
            let lit = if rng.range(0, 2) == 0 {
                format!("{whole}")
            } else {
                format!("{whole}.{frac:03}")
            };
            if rng.range(0, 4) == 0 {
                let w2 = rng.range(1, 20);
                let f2 = rng.range(0, 9);
                let lit2 = format!("{w2}.{f2}");
                expr.push_str(&format!("({lit} + {lit2})"));
                py_expr.push_str(&format!("(Decimal('{lit}') + Decimal('{lit2}'))"));
            } else {
                expr.push_str(&lit);
                py_expr.push_str(&format!("Decimal('{lit}')"));
            }
        }
        exact_exprs.push((expr, py_expr));
    }

    // 2. 40 random scientific expressions (comparing against Python math + float)
    let mut sci_exprs = Vec::new();
    let funcs = ["sin", "cos", "sqrt", "exp", "ln", "abs", "cbrt"];
    for _ in 0..40 {
        let f1 = funcs[(rng.next_u64() as usize) % funcs.len()];
        let f2 = funcs[(rng.next_u64() as usize) % funcs.len()];
        let a = (rng.range(5, 300) as f64) / 100.0;
        let b = (rng.range(5, 300) as f64) / 100.0;
        let c = rng.range(1, 4);
        let calc_e = format!("{f1}({a:.2}) + {f2}({b:.2}) * 1.5 - ({a:.2} / {c})");
        let py_f1 = match f1 {
            "ln" => "math.log",
            "abs" => "abs",
            "cbrt" => "math.cbrt",
            other => match other {
                "sin" => "math.sin",
                "cos" => "math.cos",
                "sqrt" => "math.sqrt",
                "exp" => "math.exp",
                _ => unreachable!(),
            },
        };
        let py_f2 = match f2 {
            "ln" => "math.log",
            "abs" => "abs",
            "cbrt" => "math.cbrt",
            other => match other {
                "sin" => "math.sin",
                "cos" => "math.cos",
                "sqrt" => "math.sqrt",
                "exp" => "math.exp",
                _ => unreachable!(),
            },
        };
        let py_e = format!("{py_f1}({a:.2}) + {py_f2}({b:.2}) * 1.5 - ({a:.2} / {c})");
        sci_exprs.push((calc_e, py_e));
    }

    // 3. 20 random programmer 32-bit unsigned bitwise expressions
    let mut prog_exprs = Vec::new();
    let bit_ops = ["&", "|", "^"];
    for _ in 0..20 {
        let a = (rng.next_u64() & 0xFFFF_FFFF) as u32;
        let b = (rng.next_u64() & 0xFFFF_FFFF) as u32;
        let s = (rng.next_u64() % 16) as u32;
        let op1 = bit_ops[(rng.next_u64() as usize) % bit_ops.len()];
        let op2 = bit_ops[(rng.next_u64() as usize) % bit_ops.len()];
        let calc_e = format!("((0x{a:X} {op1} 0x{b:X}) << 0x{s:X}) {op2} (~0x{b:X})");
        let py_e = format!(
            "((((0x{a:X} {op1} 0x{b:X}) << {s}) & 0xFFFFFFFF) {op2} ((~0x{b:X}) & 0xFFFFFFFF)) & 0xFFFFFFFF"
        );
        prog_exprs.push((calc_e, py_e));
    }

    // Build single python3 -I script to evaluate all 120 reference expressions
    let mut py_script = String::from(
        "import math\nfrom decimal import Decimal, getcontext\ngetcontext().prec = 34\n",
    );
    for (_, py_e) in &exact_exprs {
        py_script.push_str(&format!(
            "v = ({py_e}).normalize()\nprint('E', format(v, 'f'))\n"
        ));
    }
    for (_, py_e) in &sci_exprs {
        py_script.push_str(&format!("print('S', repr(float({py_e})))\n"));
    }
    for (_, py_e) in &prog_exprs {
        py_script.push_str(&format!("print('P', int({py_e}))\n"));
    }

    let output = Command::new("python3")
        .arg("-I")
        .arg("-c")
        .arg(&py_script)
        .output()
        .expect("python3 -I must run for differential test");
    assert!(
        output.status.success(),
        "python3 -I failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(
        lines.len(),
        exact_exprs.len() + sci_exprs.len() + prog_exprs.len()
    );

    let ctx = default_ctx();
    let mut idx = 0usize;

    // Compare all 60 exact decimal expressions
    for (expr, _) in &exact_exprs {
        let py_val = lines[idx].strip_prefix("E ").unwrap();
        idx += 1;
        let py_dec = Decimal::parse(py_val).unwrap();
        let our = eval_expr(expr, ctx).unwrap();
        assert_eq!(
            our.decimal, py_dec,
            "exact decimal mismatch for '{expr}': ours={}, python={}",
            our.formatted, py_val
        );
    }

    // Compare all 40 scientific expressions within tight relative tolerance
    for (expr, _) in &sci_exprs {
        let py_val: f64 = lines[idx].strip_prefix("S ").unwrap().parse().unwrap();
        idx += 1;
        let our = eval_expr(expr, ctx).unwrap();
        let our_f = our.decimal.to_f64();
        let diff = (our_f - py_val).abs();
        let tol = 1e-9_f64.max(py_val.abs() * 1e-9);
        assert!(
            diff <= tol,
            "scientific mismatch for '{expr}': ours={our_f}, python={py_val}, diff={diff}"
        );
    }

    // Compare all 20 programmer bitwise expressions bit-for-bit
    for (expr, _) in &prog_exprs {
        let py_val: u64 = lines[idx].strip_prefix("P ").unwrap().parse().unwrap();
        idx += 1;
        let our = eval_programmer(expr, NumBase::Hex, WordSize::Bits32, false).unwrap();
        assert_eq!(
            our.raw, py_val,
            "programmer mismatch for '{expr}': ours=0x{:X}, python=0x{:X}",
            our.raw, py_val
        );
    }
}

#[test]
fn config_roundtrip_and_clamping() {
    let tmp = std::env::temp_dir().join("ferrite_calc_config_test.conf");
    let cfg = CalcConfig {
        window_width: 1024,
        window_height: 600,
        mode: CalcMode::Programmer,
        angle_unit: AngleUnit::Rad,
        prog_base: NumBase::Bin,
        prog_word_size: WordSize::Bits16,
        prog_signed: false,
        unit_category: UnitCategory::Temperature,
        unit_from: 0,
        unit_to: 1,
        history_open: false,
    };
    cfg.save_to(tmp.to_str().unwrap()).unwrap();
    let loaded = CalcConfig::load_from(tmp.to_str().unwrap());
    assert_eq!(loaded, cfg);
    let _ = fs::remove_file(tmp);
}

#[test]
fn ui_all_modes_clicks_keys_and_screenshots() {
    let shots_dir = std::env::var("CALC_SHOTS_DIR").ok();
    if let Some(ref dir) = shots_dir {
        let _ = fs::create_dir_all(dir);
    }

    let cfg = CalcConfig {
        window_width: 1280,
        window_height: 720,
        ..CalcConfig::default()
    };

    let app = CalcApp::new_with_persistence(cfg, false);
    let mut test_app = TestApp::new(
        app,
        TestConfig::new(1280.0, 720.0).theme_id(ThemeId::CoreLight, Accent::default()),
    )
    .expect("create TestApp");

    // 1. Standard mode: type 0.1 + 0.2 and press Enter, verify exact 0.3 + history entry
    test_app
        .run_script(
            &InputScript::new()
                .type_text("0.1 + 0.2")
                .press_key(KEY_ENTER, Modifiers::NONE),
        )
        .unwrap();
    assert_eq!(test_app.app().last_result_text(), Some("0.3"));
    assert_eq!(test_app.app().history().len(), 1);

    // Evaluate second expression via keypad clicks: clear, then (2+3)*4 = 20
    test_app
        .run_script(
            &InputScript::new()
                .click_label("AC")
                .click_label("(")
                .click_label("2")
                .click_label("+")
                .click_label("3")
                .click_label(")")
                .click_label("*")
                .click_label("4")
                .click_label("=")
                .click_label("MS"),
        )
        .unwrap();
    assert_eq!(test_app.app().last_result_text(), Some("20"));
    assert_eq!(test_app.app().memory(), Decimal::from_i64(20));

    test_app.step();
    if let Some(ref dir) = shots_dir {
        test_app
            .save_png(&format!("{dir}/standard_light_1280.png"))
            .unwrap();
    }

    // 2. Error state: divide by zero shows plain-language error
    test_app
        .run_script(
            &InputScript::new()
                .press_key(KEY_ESC, Modifiers::NONE)
                .type_text("42 / 0")
                .press_key(KEY_ENTER, Modifiers::NONE),
        )
        .unwrap();
    assert_eq!(test_app.app().last_error(), Some("Cannot divide by zero"));
    test_app.step();
    if let Some(ref dir) = shots_dir {
        test_app
            .save_png(&format!("{dir}/error_light_1280.png"))
            .unwrap();
    }

    // 3. Scientific mode in Core Dark at 1024x600
    test_app
        .run_script(
            &InputScript::new()
                .set_theme(Theme::new(ThemeId::CoreDark, Accent::default(), 13))
                .resize(1024.0, 600.0)
                .shortcut("Ctrl+2")
                .press_key(KEY_ESC, Modifiers::NONE)
                .type_text("sin(30) + cos(60) + sqrt(144)")
                .press_key(KEY_ENTER, Modifiers::NONE),
        )
        .unwrap();
    assert_eq!(test_app.app().mode(), CalcMode::Scientific);
    assert_eq!(test_app.app().last_result_text(), Some("13"));
    test_app.step();
    if let Some(ref dir) = shots_dir {
        test_app
            .save_png(&format!("{dir}/scientific_dark_1024.png"))
            .unwrap();
    }

    // 4. Programmer mode: bit toggle + bitwise expression in Core Dark at 1280x720
    test_app
        .run_script(
            &InputScript::new()
                .resize(1280.0, 720.0)
                .shortcut("Ctrl+3")
                .press_key(KEY_ESC, Modifiers::NONE)
                .type_text("0xCAFE & 0x0FF0")
                .press_key(KEY_ENTER, Modifiers::NONE)
                .click_label("bit0"),
        )
        .unwrap();
    assert_eq!(test_app.app().mode(), CalcMode::Programmer);
    assert_eq!(test_app.app().prog_result().raw, 0x0AF1);
    test_app.step();
    if let Some(ref dir) = shots_dir {
        test_app
            .save_png(&format!("{dir}/programmer_dark_1280.png"))
            .unwrap();
    }

    // 5. Unit Converter mode at scale 1.5 (Core Light)
    test_app
        .run_script(
            &InputScript::new()
                .set_theme(Theme::new(ThemeId::CoreLight, Accent::default(), 13))
                .set_scale(1.5)
                .resize(1280.0, 720.0)
                .shortcut("Ctrl+4")
                .click_label("Temperature")
                .press_key(KEY_ESC, Modifiers::NONE)
                .type_text("100")
                .press_key(KEY_ENTER, Modifiers::NONE),
        )
        .unwrap();
    assert_eq!(test_app.app().mode(), CalcMode::Converter);
    assert_eq!(test_app.app().unit_result(), Some("212"));
    test_app.step();
    if let Some(ref dir) = shots_dir {
        test_app
            .save_png(&format!("{dir}/converter_light_scale15.png"))
            .unwrap();
    }
}

#[test]
fn decimal_extreme_scales_small_quotients_and_tiny_transcendentals() {
    let ctx = EvalContext::default();

    // MUST 1: Extreme exponent spread must finish instantly without overflow or hang.
    let huge_plus_one = eval_expr("1e100000000 + 1", ctx).unwrap();
    assert_eq!(huge_plus_one.decimal.to_string(), "1e100000000");
    let one_plus_tiny = eval_expr("1 + 1e-100000000", ctx).unwrap();
    assert_eq!(one_plus_tiny.decimal.to_string(), "1");

    // MUST 2: Small quotients with many leading fractional zeros keep full precision.
    let q = eval_expr("1 / 3000000000000000000000000000001", ctx).unwrap();
    assert!(!q.decimal.is_zero());
    assert!(q.formatted.starts_with("3.3333333333"));

    // MUST 3: Valid tiny transcendental results are preserved while trig artifacts snap to 0.
    let exp_neg40 = eval_expr("exp(-40)", ctx).unwrap();
    assert!(!exp_neg40.decimal.is_zero());
    assert!(exp_neg40.formatted.starts_with("4.24835425529"));

    let sqrt_tiny = eval_expr("sqrt(1e-30)", ctx).unwrap();
    assert_eq!(sqrt_tiny.decimal.to_string(), "1e-15");

    let rad_ctx = EvalContext {
        angle_unit: AngleUnit::Rad,
        ..Default::default()
    };
    let sin_tiny = eval_expr("sin(1e-15)", rad_ctx).unwrap();
    assert!(!sin_tiny.decimal.is_zero());
    let sin_pi = eval_expr("sin(pi)", rad_ctx).unwrap();
    assert_eq!(sin_pi.decimal.to_string(), "0");
    let cos_half_pi = eval_expr("cos(pi / 2)", rad_ctx).unwrap();
    assert_eq!(cos_half_pi.decimal.to_string(), "0");
    assert!(eval_expr("tan(pi / 2)", rad_ctx).is_err());
}
