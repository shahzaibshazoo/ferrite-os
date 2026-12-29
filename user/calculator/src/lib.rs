//! Ferrite OS graphical calculator with exact decimal arithmetic, scientific
//! functions, programmer bit-level inspection, and unit conversion.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod app;
pub mod config;
pub mod decimal;
pub mod engine;
pub mod math;
pub mod units;

pub use app::{CalcApp, CalcMode};
pub use config::CalcConfig;
pub use decimal::Decimal;
pub use engine::{
    AngleUnit, CalcError, EvalContext, EvalResult, NumBase, ProgEvalResult, WordSize, eval_expr,
    eval_programmer,
};
pub use units::{UnitCategory, UnitDef, convert_unit};
