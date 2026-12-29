//! Exact decimal unit converter covering all nine categories: length, mass,
//! temperature, data, time, speed, area, volume, and energy.

use crate::decimal::{Decimal, DecimalError};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnitCategory {
    Length,
    Mass,
    Temperature,
    Data,
    Time,
    Speed,
    Area,
    Volume,
    Energy,
}

impl UnitCategory {
    pub const ALL: [UnitCategory; 9] = [
        UnitCategory::Length,
        UnitCategory::Mass,
        UnitCategory::Temperature,
        UnitCategory::Data,
        UnitCategory::Time,
        UnitCategory::Speed,
        UnitCategory::Area,
        UnitCategory::Volume,
        UnitCategory::Energy,
    ];

    pub const fn id(self) -> &'static str {
        match self {
            UnitCategory::Length => "length",
            UnitCategory::Mass => "mass",
            UnitCategory::Temperature => "temperature",
            UnitCategory::Data => "data",
            UnitCategory::Time => "time",
            UnitCategory::Speed => "speed",
            UnitCategory::Area => "area",
            UnitCategory::Volume => "volume",
            UnitCategory::Energy => "energy",
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            UnitCategory::Length => "Length",
            UnitCategory::Mass => "Mass",
            UnitCategory::Temperature => "Temperature",
            UnitCategory::Data => "Data",
            UnitCategory::Time => "Time",
            UnitCategory::Speed => "Speed",
            UnitCategory::Area => "Area",
            UnitCategory::Volume => "Volume",
            UnitCategory::Energy => "Energy",
        }
    }

    pub fn from_id(id: &str) -> Option<UnitCategory> {
        UnitCategory::ALL.into_iter().find(|c| c.id() == id)
    }

    pub fn units(self) -> &'static [UnitDef] {
        match self {
            UnitCategory::Length => LENGTH_UNITS,
            UnitCategory::Mass => MASS_UNITS,
            UnitCategory::Temperature => TEMP_UNITS,
            UnitCategory::Data => DATA_UNITS,
            UnitCategory::Time => TIME_UNITS,
            UnitCategory::Speed => SPEED_UNITS,
            UnitCategory::Area => AREA_UNITS,
            UnitCategory::Volume => VOLUME_UNITS,
            UnitCategory::Energy => ENERGY_UNITS,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnitDef {
    pub symbol: &'static str,
    pub name: &'static str,
    /// Exact decimal factor to base SI unit (`numerator / denominator`), ignored for Temperature.
    pub to_base: &'static str,
    pub base_div: &'static str,
}

const LENGTH_UNITS: &[UnitDef] = &[
    UnitDef {
        symbol: "mm",
        name: "Millimetre",
        to_base: "0.001",
        base_div: "1",
    },
    UnitDef {
        symbol: "cm",
        name: "Centimetre",
        to_base: "0.01",
        base_div: "1",
    },
    UnitDef {
        symbol: "m",
        name: "Metre",
        to_base: "1",
        base_div: "1",
    },
    UnitDef {
        symbol: "km",
        name: "Kilometre",
        to_base: "1000",
        base_div: "1",
    },
    UnitDef {
        symbol: "in",
        name: "Inch",
        to_base: "0.0254",
        base_div: "1",
    },
    UnitDef {
        symbol: "ft",
        name: "Foot",
        to_base: "0.3048",
        base_div: "1",
    },
    UnitDef {
        symbol: "yd",
        name: "Yard",
        to_base: "0.9144",
        base_div: "1",
    },
    UnitDef {
        symbol: "mi",
        name: "Mile",
        to_base: "1609.344",
        base_div: "1",
    },
    UnitDef {
        symbol: "nmi",
        name: "Nautical mile",
        to_base: "1852",
        base_div: "1",
    },
];

const MASS_UNITS: &[UnitDef] = &[
    UnitDef {
        symbol: "mg",
        name: "Milligram",
        to_base: "0.000001",
        base_div: "1",
    },
    UnitDef {
        symbol: "g",
        name: "Gram",
        to_base: "0.001",
        base_div: "1",
    },
    UnitDef {
        symbol: "kg",
        name: "Kilogram",
        to_base: "1",
        base_div: "1",
    },
    UnitDef {
        symbol: "t",
        name: "Tonne",
        to_base: "1000",
        base_div: "1",
    },
    UnitDef {
        symbol: "oz",
        name: "Ounce",
        to_base: "0.028349523125",
        base_div: "1",
    },
    UnitDef {
        symbol: "lb",
        name: "Pound",
        to_base: "0.45359237",
        base_div: "1",
    },
    UnitDef {
        symbol: "st",
        name: "Stone",
        to_base: "6.35029318",
        base_div: "1",
    },
];

const TEMP_UNITS: &[UnitDef] = &[
    UnitDef {
        symbol: "C",
        name: "Celsius",
        to_base: "1",
        base_div: "1",
    },
    UnitDef {
        symbol: "F",
        name: "Fahrenheit",
        to_base: "1",
        base_div: "1",
    },
    UnitDef {
        symbol: "K",
        name: "Kelvin",
        to_base: "1",
        base_div: "1",
    },
];

const DATA_UNITS: &[UnitDef] = &[
    UnitDef {
        symbol: "bit",
        name: "Bit",
        to_base: "1",
        base_div: "8",
    },
    UnitDef {
        symbol: "B",
        name: "Byte",
        to_base: "1",
        base_div: "1",
    },
    UnitDef {
        symbol: "KB",
        name: "Kilobyte (1000 B)",
        to_base: "1000",
        base_div: "1",
    },
    UnitDef {
        symbol: "MB",
        name: "Megabyte (10^6 B)",
        to_base: "1000000",
        base_div: "1",
    },
    UnitDef {
        symbol: "GB",
        name: "Gigabyte (10^9 B)",
        to_base: "1000000000",
        base_div: "1",
    },
    UnitDef {
        symbol: "TB",
        name: "Terabyte (10^12 B)",
        to_base: "1000000000000",
        base_div: "1",
    },
    UnitDef {
        symbol: "KiB",
        name: "Kibibyte (1024 B)",
        to_base: "1024",
        base_div: "1",
    },
    UnitDef {
        symbol: "MiB",
        name: "Mebibyte (1024^2 B)",
        to_base: "1048576",
        base_div: "1",
    },
    UnitDef {
        symbol: "GiB",
        name: "Gibibyte (1024^3 B)",
        to_base: "1073741824",
        base_div: "1",
    },
    UnitDef {
        symbol: "TiB",
        name: "Tebibyte (1024^4 B)",
        to_base: "1099511627776",
        base_div: "1",
    },
];

const TIME_UNITS: &[UnitDef] = &[
    UnitDef {
        symbol: "ns",
        name: "Nanosecond",
        to_base: "0.000000001",
        base_div: "1",
    },
    UnitDef {
        symbol: "us",
        name: "Microsecond",
        to_base: "0.000001",
        base_div: "1",
    },
    UnitDef {
        symbol: "ms",
        name: "Millisecond",
        to_base: "0.001",
        base_div: "1",
    },
    UnitDef {
        symbol: "s",
        name: "Second",
        to_base: "1",
        base_div: "1",
    },
    UnitDef {
        symbol: "min",
        name: "Minute",
        to_base: "60",
        base_div: "1",
    },
    UnitDef {
        symbol: "h",
        name: "Hour",
        to_base: "3600",
        base_div: "1",
    },
    UnitDef {
        symbol: "d",
        name: "Day",
        to_base: "86400",
        base_div: "1",
    },
    UnitDef {
        symbol: "wk",
        name: "Week",
        to_base: "604800",
        base_div: "1",
    },
    UnitDef {
        symbol: "yr",
        name: "Year (365 d)",
        to_base: "31536000",
        base_div: "1",
    },
];

const SPEED_UNITS: &[UnitDef] = &[
    UnitDef {
        symbol: "m/s",
        name: "Metres per second",
        to_base: "1",
        base_div: "1",
    },
    UnitDef {
        symbol: "km/h",
        name: "Kilometres per hour",
        to_base: "10",
        base_div: "36",
    },
    UnitDef {
        symbol: "mph",
        name: "Miles per hour",
        to_base: "1609.344",
        base_div: "3600",
    },
    UnitDef {
        symbol: "kn",
        name: "Knot",
        to_base: "1852",
        base_div: "3600",
    },
    UnitDef {
        symbol: "ft/s",
        name: "Feet per second",
        to_base: "0.3048",
        base_div: "1",
    },
];

const AREA_UNITS: &[UnitDef] = &[
    UnitDef {
        symbol: "mm2",
        name: "Square millimetre",
        to_base: "0.000001",
        base_div: "1",
    },
    UnitDef {
        symbol: "cm2",
        name: "Square centimetre",
        to_base: "0.0001",
        base_div: "1",
    },
    UnitDef {
        symbol: "m2",
        name: "Square metre",
        to_base: "1",
        base_div: "1",
    },
    UnitDef {
        symbol: "ha",
        name: "Hectare",
        to_base: "10000",
        base_div: "1",
    },
    UnitDef {
        symbol: "km2",
        name: "Square kilometre",
        to_base: "1000000",
        base_div: "1",
    },
    UnitDef {
        symbol: "in2",
        name: "Square inch",
        to_base: "0.00064516",
        base_div: "1",
    },
    UnitDef {
        symbol: "ft2",
        name: "Square foot",
        to_base: "0.09290304",
        base_div: "1",
    },
    UnitDef {
        symbol: "ac",
        name: "Acre",
        to_base: "4046.8564224",
        base_div: "1",
    },
    UnitDef {
        symbol: "mi2",
        name: "Square mile",
        to_base: "2589988.110336",
        base_div: "1",
    },
];

const VOLUME_UNITS: &[UnitDef] = &[
    UnitDef {
        symbol: "mL",
        name: "Millilitre",
        to_base: "0.001",
        base_div: "1",
    },
    UnitDef {
        symbol: "cL",
        name: "Centilitre",
        to_base: "0.01",
        base_div: "1",
    },
    UnitDef {
        symbol: "L",
        name: "Litre",
        to_base: "1",
        base_div: "1",
    },
    UnitDef {
        symbol: "m3",
        name: "Cubic metre",
        to_base: "1000",
        base_div: "1",
    },
    UnitDef {
        symbol: "tsp",
        name: "US teaspoon",
        to_base: "0.00492892159375",
        base_div: "1",
    },
    UnitDef {
        symbol: "tbsp",
        name: "US tablespoon",
        to_base: "0.01478676478125",
        base_div: "1",
    },
    UnitDef {
        symbol: "fl oz",
        name: "US fluid ounce",
        to_base: "0.0295735295625",
        base_div: "1",
    },
    UnitDef {
        symbol: "cup",
        name: "US cup",
        to_base: "0.2365882365",
        base_div: "1",
    },
    UnitDef {
        symbol: "pt",
        name: "US pint",
        to_base: "0.473176473",
        base_div: "1",
    },
    UnitDef {
        symbol: "gal",
        name: "US gallon",
        to_base: "3.785411784",
        base_div: "1",
    },
];

const ENERGY_UNITS: &[UnitDef] = &[
    UnitDef {
        symbol: "J",
        name: "Joule",
        to_base: "1",
        base_div: "1",
    },
    UnitDef {
        symbol: "kJ",
        name: "Kilojoule",
        to_base: "1000",
        base_div: "1",
    },
    UnitDef {
        symbol: "MJ",
        name: "Megajoule",
        to_base: "1000000",
        base_div: "1",
    },
    UnitDef {
        symbol: "Wh",
        name: "Watt-hour",
        to_base: "3600",
        base_div: "1",
    },
    UnitDef {
        symbol: "kWh",
        name: "Kilowatt-hour",
        to_base: "3600000",
        base_div: "1",
    },
    UnitDef {
        symbol: "cal",
        name: "Calorie (thermochem)",
        to_base: "4.184",
        base_div: "1",
    },
    UnitDef {
        symbol: "kcal",
        name: "Kilocalorie",
        to_base: "4184",
        base_div: "1",
    },
    UnitDef {
        symbol: "eV",
        name: "Electronvolt",
        to_base: "0.0000000000000000001602176634",
        base_div: "1",
    },
    UnitDef {
        symbol: "BTU",
        name: "British thermal unit",
        to_base: "1055.05585262",
        base_div: "1",
    },
];

/// Converts `value` between unit indices `from_idx` and `to_idx` in `category`.
pub fn convert_unit(
    category: UnitCategory,
    value: Decimal,
    from_idx: usize,
    to_idx: usize,
) -> Result<Decimal, DecimalError> {
    let units = category.units();
    if from_idx >= units.len() || to_idx >= units.len() {
        return Err(DecimalError::InvalidNumber);
    }
    if from_idx == to_idx {
        return Ok(value);
    }
    if category == UnitCategory::Temperature {
        return convert_temp(value, units[from_idx].symbol, units[to_idx].symbol);
    }
    let from = &units[from_idx];
    let to = &units[to_idx];
    let fn_num = Decimal::parse(from.to_base)?;
    let fn_den = Decimal::parse(from.base_div)?;
    let tn_num = Decimal::parse(to.to_base)?;
    let tn_den = Decimal::parse(to.base_div)?;
    // base = value * fn_num / fn_den; out = base * tn_den / tn_num
    let num = value.checked_mul(fn_num)?.checked_mul(tn_den)?;
    let den = fn_den.checked_mul(tn_num)?;
    num.checked_div(den)
}

fn convert_temp(val: Decimal, from: &str, to: &str) -> Result<Decimal, DecimalError> {
    let k_offset = Decimal::parse("273.15")?;
    let f32 = Decimal::from_i64(32);
    let nine = Decimal::from_i64(9);
    let five = Decimal::from_i64(5);

    let celsius = match from {
        "C" => val,
        "K" => val.checked_sub(k_offset)?,
        "F" => val.checked_sub(f32)?.checked_mul(five)?.checked_div(nine)?,
        _ => return Err(DecimalError::InvalidNumber),
    };
    match to {
        "C" => Ok(celsius),
        "K" => celsius.checked_add(k_offset),
        "F" => celsius
            .checked_mul(nine)?
            .checked_div(five)?
            .checked_add(f32),
        _ => Err(DecimalError::InvalidNumber),
    }
}
