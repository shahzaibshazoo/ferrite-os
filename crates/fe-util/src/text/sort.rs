//! Natural order: `file2` comes before `file10`.

use core::cmp::Ordering;

fn lower(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

/// Splits off the digits at the start.
fn number(s: &str) -> (&str, &str) {
    let end = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    s.split_at(end)
}

/// Compares text with its runs of digits read as numbers, without regard to
/// case. Strings that are equal in this sense are ordered by their leading
/// zeros and then by their bytes, so only identical strings compare as equal.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut x, mut y) = (a, b);
    let mut zeros = Ordering::Equal;
    loop {
        let (cx, cy) = match (x.chars().next(), y.chars().next()) {
            (None, None) => return zeros.then_with(|| a.cmp(b)),
            (None, _) => return Ordering::Less,
            (_, None) => return Ordering::Greater,
            (Some(cx), Some(cy)) => (cx, cy),
        };
        if cx.is_ascii_digit() && cy.is_ascii_digit() {
            let (nx, rest_x) = number(x);
            let (ny, rest_y) = number(y);
            let (vx, vy) = (nx.trim_start_matches('0'), ny.trim_start_matches('0'));
            // Without leading zeros a longer number is a larger one.
            let order = vx.len().cmp(&vy.len()).then_with(|| vx.cmp(vy));
            if order != Ordering::Equal {
                return order;
            }
            zeros = zeros.then(nx.len().cmp(&ny.len()));
            x = rest_x;
            y = rest_y;
        } else {
            let order = lower(cx).cmp(&lower(cy));
            if order != Ordering::Equal {
                return order;
            }
            x = &x[cx.len_utf8()..];
            y = &y[cy.len_utf8()..];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_count_as_numbers() {
        let sorted = [
            "",
            "1",
            "01",
            "2",
            "10",
            "100000000000000000000000000000",
            "a",
            "a1b2",
            "a1b10",
            "a01b10",
            "a2",
            "File2",
            "file2",
            "file10",
            "x2-y7",
            "x2-y08",
        ];
        for (i, a) in sorted.iter().enumerate() {
            for (j, b) in sorted.iter().enumerate() {
                assert_eq!(natural_cmp(a, b), i.cmp(&j), "{a:?} {b:?}");
            }
        }
    }
}
