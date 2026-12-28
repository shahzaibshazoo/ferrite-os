//! Dead keys: an accent followed by a letter gives the accented letter.

use fe_ulib::prelude::*;

/// For each accent, as it looks on its own, pairs of a letter and the letter
/// with the accent.
const TABLE: &[(char, &str)] = &[
    ('´', "aáAÁeéEÉiíIÍoóOÓuúUÚyýYÝcćCĆnńNŃsśSŚzźZŹlĺLĹrŕRŔgǵGǴ"),
    ('`', "aàAÀeèEÈiìIÌoòOÒuùUÙyỳYỲnǹNǸ"),
    ('^', "aâAÂeêEÊiîIÎoôOÔuûUÛyŷYŶcĉCĈgĝGĜhĥHĤjĵJĴsŝSŜwŵWŴ"),
    ('~', "aãAÃnñNÑoõOÕiĩIĨuũUŨ"),
    ('¨', "aäAÄeëEËiïIÏoöOÖuüUÜyÿYŸwẅWẄ"),
    ('°', "aåAÅuůUŮ"),
    (
        'ˇ',
        "cčCČdďDĎeěEĚlľLĽnňNŇrřRŘsšSŠtťTŤzžZŽaǎAǍiǐIǏoǒOǑuǔUǓgǧGǦ",
    ),
    ('¸', "cçCÇsşSŞtţTŢgģGĢkķKĶlļLĻnņNŅrŗRŖ"),
    ('˛', "aąAĄeęEĘiįIĮuųUŲ"),
    ('¯', "aāAĀeēEĒiīIĪoōOŌuūUŪ"),
    ('˘', "aăAĂgğGĞeĕEĔiĭIĬoŏOŎuŭUŬ"),
    ('˝', "oőOŐuűUŰ"),
    ('˙', "cċCĊeėEĖgġGĠIİzżZŻ"),
];

/// The accent that a table entry from U+0300 to U+036F stands for.
pub(super) fn accent(marker: char) -> Option<char> {
    Some(match marker {
        '\u{300}' => '`',
        '\u{301}' => '´',
        '\u{302}' => '^',
        '\u{303}' => '~',
        '\u{304}' => '¯',
        '\u{306}' => '˘',
        '\u{307}' => '˙',
        '\u{308}' => '¨',
        '\u{30A}' => '°',
        '\u{30B}' => '˝',
        '\u{30C}' => 'ˇ',
        '\u{327}' => '¸',
        '\u{328}' => '˛',
        _ => return None,
    })
}

/// The one character for an accent and a letter, if there is one.
fn combine(accent: char, letter: char) -> Option<char> {
    let (_, pairs) = TABLE.iter().find(|(a, _)| *a == accent)?;
    let mut chars = pairs.chars();
    while let (Some(plain), Some(accented)) = (chars.next(), chars.next()) {
        if plain == letter {
            return Some(accented);
        }
    }
    None
}

/// What is typed by `c` when the dead key of `accent` was pressed before. A
/// space or the accent itself give the accent alone, and a letter that does
/// not take it gives both.
pub(super) fn after_dead(accent: char, c: char, text: &mut String) {
    if c == ' ' || c == accent {
        text.push(accent);
    } else if let Some(both) = combine(accent, c) {
        text.push(both);
    } else {
        text.push(accent);
        text.push(c);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_is_made_of_pairs() {
        for &(accent, pairs) in TABLE {
            let chars: Vec<char> = pairs.chars().collect();
            assert!(chars.len().is_multiple_of(2), "{accent}");
            for pair in chars.chunks(2) {
                // A plain ASCII letter and something beyond ASCII.
                assert!(pair[0].is_ascii_alphabetic(), "{accent} {pair:?}");
                assert!(!pair[1].is_ascii(), "{accent} {pair:?}");
                assert_eq!(pair[0].is_uppercase(), pair[1].is_uppercase(), "{pair:?}");
            }
        }
    }

    #[test]
    fn every_marker_has_a_table() {
        let markers = (0x300..0x370).filter_map(char::from_u32);
        let mut found = 0;
        for a in markers.filter_map(accent) {
            assert!(TABLE.iter().any(|t| t.0 == a), "{a}");
            found += 1;
        }
        assert_eq!(found, TABLE.len());
    }
}
