//! The characters of each layout, as printed on the keys of the national
//! keyboards. Urdu follows the CRULP phonetic layout and Arabic the phonetic
//! layout of the Macintosh, both with the letters on the Latin keys that sound
//! alike.
//!
//! A table has one string per key, row by row from left to right, with up to
//! four characters: plain, with Shift, with AltGr, with Shift and AltGr. `\0`
//! marks a level without a character. A character from U+0300 to U+036F stands
//! for a dead key:
//!
//! | code | accent | code | accent |
//! |---|---|---|---|
//! | 0300 | grave | 0308 | diaeresis |
//! | 0301 | acute | 030A | ring |
//! | 0302 | circumflex | 030B | double acute |
//! | 0303 | tilde | 030C | caron |
//! | 0304 | macron | 0327 | cedilla |
//! | 0306 | breve | 0328 | ogonek |
//! | 0307 | dot above | | |

/// The four rows of a keyboard and the space bar.
pub(super) struct Table {
    /// Left of 1, then 1 to 0 and the two keys before Backspace.
    pub number: [&'static str; 13],
    /// From Q to the key before Enter.
    pub upper: [&'static str; 12],
    /// From A to the apostrophe, then the key that is left of Enter on ISO
    /// keyboards and above it on ANSI ones.
    pub home: [&'static str; 12],
    /// The key that only ISO keyboards have left of Z, then Z to the slash.
    pub lower: [&'static str; 11],
    pub space: &'static str,
}

pub(super) static US: Table = Table {
    number: [
        "`~", "1!", "2@", "3#", "4$", "5%", "6^", "7&", "8*", "9(", "0)", "-_", "=+",
    ],
    upper: [
        "qQ", "wW", "eE", "rR", "tT", "yY", "uU", "iI", "oO", "pP", "[{", "]}",
    ],
    home: [
        "aA", "sS", "dD", "fF", "gG", "hH", "jJ", "kK", "lL", ";:", "'\"", "\\|",
    ],
    lower: [
        "<>", "zZ", "xX", "cC", "vV", "bB", "nN", "mM", ",<", ".>", "/?",
    ],
    space: " ",
};

pub(super) static UK: Table = Table {
    number: [
        "`¬||",
        "1!",
        "2\"²",
        "3£³",
        "4$€",
        "5%½",
        "6^¾",
        "7&{",
        "8*[",
        "9(]",
        "0)}",
        "-_\\",
        "=+\u{327}",
    ],
    upper: [
        "qQ@", "wW", "eEéÉ", "rR", "tT", "yY", "uUúÚ", "iIíÍ", "oOóÓ", "pP", "[{", "]}",
    ],
    home: [
        "aAáÁ",
        "sS",
        "dD",
        "fF",
        "gG",
        "hH",
        "jJ",
        "kK",
        "lL",
        ";:",
        "'@\u{302}",
        "#~\u{300}",
    ],
    lower: [
        "\\||¦", "zZ", "xX", "cC", "vV", "bB", "nN", "mM", ",<", ".>", "/?",
    ],
    space: " ",
};

pub(super) static DE: Table = Table {
    number: [
        "\u{302}°",
        "1!¹",
        "2\"²",
        "3§³",
        "4$",
        "5%",
        "6&",
        "7/{",
        "8([",
        "9)]",
        "0=}",
        "ß?\\",
        "\u{301}\u{300}",
    ],
    upper: [
        "qQ@",
        "wW",
        "eE€€",
        "rR",
        "tT",
        "zZ",
        "uU",
        "iI",
        "oO",
        "pP",
        "üÜ\u{308}",
        "+*~",
    ],
    home: [
        "aA", "sS\0ẞ", "dD", "fF", "gG", "hH", "jJ", "kK", "lL", "öÖ", "äÄ", "#'’",
    ],
    lower: [
        "<>|", "yY»›", "xX«‹", "cC¢©", "vV„‚", "bB“‘", "nN”’", "mMµ", ",;·×", ".:…÷", "-_–—",
    ],
    space: " ",
};

pub(super) static FR: Table = Table {
    number: [
        "²~¬¬",
        "&1¹¡",
        "é2~",
        "\"3#",
        "'4{",
        "(5[",
        "-6|",
        "è7`",
        "_8\\",
        "ç9^",
        "à0@",
        ")°]",
        "=+}\u{328}",
    ],
    upper: [
        "aAæÆ",
        "zZ«<",
        "eE€¢",
        "rR",
        "tT",
        "yY",
        "uU",
        "iI",
        "oO",
        "pP",
        "\u{302}\u{308}\u{308}\u{30A}",
        "$£¤\u{304}",
    ],
    home: [
        "qQ@",
        "sS",
        "dD",
        "fF",
        "gG",
        "hH",
        "jJ",
        "kK",
        "lL",
        "mMµº",
        "ù%\u{302}\u{30C}",
        "*µ\u{300}\u{306}",
    ],
    lower: [
        "<>|¦",
        "wW",
        "xX",
        "cC",
        "vV",
        "bB",
        "nN",
        ",?\u{301}\u{30B}",
        ";.•×",
        ":/·÷",
        "!§",
    ],
    space: " ",
};

pub(super) static ES: Table = Table {
    number: [
        "ºª\\\\",
        "1!|¡",
        "2\"@",
        "3·#",
        "4$~",
        "5%½",
        "6&¬",
        "7/{",
        "8([",
        "9)]",
        "0=}",
        "'?\\¿",
        "¡¿\u{327}",
    ],
    upper: [
        "qQ@",
        "wW",
        "eE€",
        "rR",
        "tT",
        "yY",
        "uU",
        "iI",
        "oO",
        "pP",
        "\u{300}\u{302}[",
        "+*]",
    ],
    home: [
        "aA",
        "sS",
        "dD",
        "fF",
        "gG",
        "hH",
        "jJ",
        "kK",
        "lL",
        "ñÑ\u{303}",
        "\u{301}\u{308}{",
        "çÇ}",
    ],
    lower: [
        "<>|¦", "zZ", "xX", "cC", "vV", "bB", "nN", "mM", ",;", ".:", "-_",
    ],
    space: " ",
};

pub(super) static IT: Table = Table {
    number: [
        "\\|¬¦",
        "1!¹",
        "2\"²",
        "3£³",
        "4$¼",
        "5%½",
        "6&¬",
        "7/{",
        "8([",
        "9)]",
        "0=}",
        "'?`¿",
        "ì^~\u{302}",
    ],
    upper: [
        "qQ@", "wW", "eE€", "rR", "tT", "yY", "uU", "iI", "oO", "pP", "èé[{", "+*]}",
    ],
    home: [
        "aA",
        "sS",
        "dD",
        "fF",
        "gG",
        "hH",
        "jJ",
        "kK",
        "lL",
        "òç@\u{327}",
        "à°#\u{30A}",
        "ù§\u{300}\u{306}",
    ],
    lower: [
        "<>«»",
        "zZ",
        "xX",
        "cC",
        "vV“‘",
        "bB”’",
        "nNñÑ",
        "mMµ",
        ",;\u{301}×",
        ".:·\u{308}",
        "-_\u{304}÷",
    ],
    space: " ",
};

pub(super) static PT: Table = Table {
    number: [
        "\\|¬",
        "1!¹",
        "2\"@",
        "3#£",
        "4$§",
        "5%½",
        "6&¬",
        "7/{",
        "8([",
        "9)]",
        "0=}",
        "'?\\¿",
        "«»\u{327}\u{328}",
    ],
    upper: [
        "qQ@",
        "wW",
        "eE€",
        "rR",
        "tT",
        "yY",
        "uU",
        "iI",
        "oO",
        "pP",
        "+*\u{308}\u{30A}",
        "\u{301}\u{300}\u{303}\u{304}",
    ],
    home: [
        "aA",
        "sS",
        "dD",
        "fF",
        "gG",
        "hH",
        "jJ",
        "kK",
        "lL",
        "çÇ\u{301}\u{30B}",
        "ºª\u{302}\u{30C}",
        "\u{303}\u{302}\u{300}\u{306}",
    ],
    lower: [
        "<>\\\\", "zZ«", "xX»", "cC¢", "vV", "bB", "nN", "mMµ", ",;", ".:", "-_",
    ],
    space: " ",
};

pub(super) static TR: Table = Table {
    number: [
        "\"é<°", "1!>¡", "2'£²", "3^#³", "4+$¼", "5%½", "6&¾", "7/{", "8([", "9)]±", "0=}°",
        "*?\\¿", "-_|",
    ],
    upper: [
        "qQ@",
        "wW",
        "eE€",
        "rR",
        "tT₺",
        "yY",
        "uUûÛ",
        "ıIîÎ",
        "oOôÔ",
        "pP",
        "ğĞ",
        "üÜ~\u{304}",
    ],
    home: [
        "aAâÂ",
        "sSß",
        "dD",
        "fFª",
        "gG",
        "hH",
        "jJ",
        "kK",
        "lL",
        "şŞ´\u{301}",
        "iİ'\u{30C}",
        ",;`\u{300}",
    ],
    lower: [
        "<>|¦",
        "zZ",
        "xX",
        "cC",
        "vV",
        "bB",
        "nN",
        "mMµ",
        "öÖ×",
        "çÇ·÷",
        ".:\u{307}",
    ],
    space: " ",
};

pub(super) static UR: Table = Table {
    number: [
        "~\u{64B}", "۱1!", "۲2@", "۳3#", "۴4", "۵5٪", "۶6", "۷7&", "۸8*", "۹9)", "۰0(", "-_", "=+",
    ],
    upper: [
        "ق\u{652}",
        "و\u{651}\u{602}",
        "ع\u{670}\u{656}",
        "رڑ\u{613}",
        "تٹ\u{614}",
        "ے\u{64E}\u{601}",
        "ءئ\u{654}",
        "ی\u{650}\u{611}",
        "ہۃ",
        "پ\u{64F}\u{657}",
        "]}",
        "[{",
    ],
    home: [
        "اآ\u{FDF2}",
        "سص\u{610}",
        "دڈ\u{FDFA}",
        "ف\u{651}",
        "گغ",
        "حھ\u{612}",
        "جض\u{FDFB}",
        "کخ",
        "ل\u{654}",
        "؛:",
        "'\"",
        "\\|",
    ],
    lower: [
        "|¦",
        "زذ\u{60F}",
        "شژ\u{60E}",
        "چث\u{603}",
        "طظ",
        "ب.\u{FDFD}",
        "نں\u{600}",
        "م\u{658}",
        "،<<",
        "۔٫>",
        "/؟",
    ],
    // AltGr and space types the zero width non-joiner.
    space: " \0\u{200C}",
};

pub(super) static AR: Table = Table {
    number: [
        "ــ><",
        "١!إ!",
        "٢ء❊❊",
        "٣أ##",
        "٤آ$€",
        "٥إ٪٪",
        "٦ئ&&",
        "٧ؤ^^",
        "٨ى**",
        "٩)))",
        "٠(((",
        "-___",
        "=+++",
    ],
    upper: [
        "قڤڤگ",
        "ش\u{651}\u{651}\u{651}",
        "عغی",
        "رزغڑ",
        "تثطة",
        "طظثى",
        "وے\u{64F}\u{64C}",
        "يى\u{650}\u{64D}",
        "هة\u{652}ە",
        "ةت\u{651}پ",
        "ث}]}",
        "ظ{[{",
    ],
    home: [
        "اآ\u{64E}\u{64B}",
        "سشص\u{651}",
        "دذضڈ",
        "فقڤڤ",
        "غععگ",
        "حخهچ",
        "جچخژ",
        "كگخک",
        "ل❊",
        "؛:",
        "'\"ٱ",
        "\u{654}إأآ",
    ],
    lower: [
        "ــ><", "زژظژ", "خحح", "صضثچ", "ذدظڤ", "بپپٹ", "نث\0ں", "مآآآ", "،>»❊", ".<«", "\\؟/\\",
    ],
    // AltGr and space types a no-break space.
    space: " \0\u{A0}",
};
