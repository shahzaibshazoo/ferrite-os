use fe_bcm::{Edid, EdidError, Mode};

fn finish(block: &mut [u8; 128]) {
    let sum = block[..127].iter().fold(0u8, |a, &b| a.wrapping_add(b));
    block[127] = 0u8.wrapping_sub(sum);
}

/// 1920 x 1080 at 60 Hz, 148.5 MHz, 527 mm x 296 mm.
const FULL_HD: [u8; 18] = [
    0x02, 0x3A, 0x80, 0x18, 0x71, 0x38, 0x2D, 0x40, 0x58, 0x2C, 0x45, 0x00, 0x0F, 0x28, 0x21, 0x00,
    0x00, 0x1E,
];

/// A monitor with one extension block, built after the structure of E-EDID 1.4.
pub fn monitor() -> Vec<[u8; 128]> {
    let mut b = [0u8; 128];
    b[..8].copy_from_slice(&[0, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0]);
    // "ACM", product 0x1234.
    b[8..12].copy_from_slice(&[0x04, 0x6D, 0x34, 0x12]);
    b[16..20].copy_from_slice(&[1, 34, 1, 3]);
    b[20] = 0x80;
    b[21] = 53;
    b[22] = 30;
    // 640x480@60, 800x600@60, 1024x768@60.
    b[35] = 0x21;
    b[36] = 0x08;
    for pair in b[38..54].chunks_mut(2) {
        pair.copy_from_slice(&[1, 1]);
    }
    // 1280x1024@60 (5:4) and 1600x900@60 (16:9).
    b[38..42].copy_from_slice(&[129, 0x80, 169, 0xC0]);
    b[54..72].copy_from_slice(&FULL_HD);
    b[72..90].copy_from_slice(&[
        0, 0, 0, 0xFC, 0, b'T', b'e', b's', b't', b' ', b'2', b'4', 10, 32, 32, 32, 32, 32,
    ]);
    b[126] = 1;
    finish(&mut b);

    let mut e = [0u8; 128];
    e[0] = 2;
    e[1] = 3;
    // Data blocks: video with codes 16 (marked native), 4, 31, and audio.
    e[2] = 4 + 4 + 2;
    e[4..8].copy_from_slice(&[0x43, 0x90, 4, 31]);
    e[8..10].copy_from_slice(&[0x21, 0]);
    finish(&mut e);
    vec![b, e]
}

fn flat(blocks: &[[u8; 128]]) -> Vec<u8> {
    blocks.iter().flatten().copied().collect()
}

#[test]
fn a_monitor() {
    let edid = Edid::parse(&flat(&monitor())).unwrap();
    assert_eq!(&edid.manufacturer, b"ACM");
    assert_eq!(edid.product, 0x1234);
    assert_eq!(edid.year, 2024);
    assert_eq!(edid.version, (1, 3));
    assert_eq!(edid.name(), "Test 24");
    assert!(edid.checksum_ok && edid.digital);
    assert_eq!((edid.width_mm, edid.height_mm), (527, 296));
    let t = edid.preferred.unwrap();
    assert_eq!((t.width, t.height), (1920, 1080));
    assert_eq!(t.pixel_clock_khz, 148_500);
    assert_eq!(t.refresh_millihz, 60_000);
    assert!(!t.interlaced);
    let mode = |width, height, refresh_hz| Mode {
        width,
        height,
        refresh_hz,
        interlaced: false,
    };
    for m in [
        mode(1920, 1080, 60),
        mode(1920, 1080, 50),
        mode(1600, 900, 60),
        mode(1280, 1024, 60),
        mode(1280, 720, 60),
        mode(1024, 768, 60),
        mode(800, 600, 60),
        mode(640, 480, 60),
    ] {
        assert!(edid.modes.contains(&m), "{m:?} in {:?}", edid.modes);
    }
    assert_eq!(edid.modes.len(), 8, "no duplicates");
    assert_eq!(edid.modes[0], mode(1920, 1080, 60));
}

#[test]
fn broken_data_is_refused_or_survived() {
    let good = flat(&monitor());
    assert_eq!(Edid::parse(&[]).err(), Some(EdidError::TooShort));
    assert_eq!(Edid::parse(&good[..127]).err(), Some(EdidError::TooShort));
    let mut bad = good.clone();
    bad[0] = 1;
    assert_eq!(Edid::parse(&bad).err(), Some(EdidError::BadHeader));
    let mut bad = good.clone();
    bad[127] ^= 1;
    assert!(!Edid::parse(&bad).unwrap().checksum_ok);
    // Announces 255 extensions that are not there.
    let mut bad = good[..128].to_vec();
    bad[126] = 255;
    assert!(Edid::parse(&bad).is_ok());

    // Random blocks behind a correct header, and random extensions.
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut random = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for round in 0..20_000 {
        let mut data: Vec<u8> = (0..128 * (1 + round % 4)).map(|_| random() as u8).collect();
        data[..8].copy_from_slice(&good[..8]);
        if data.len() > 128 {
            data[126] = 3;
            data[128] = 2;
            data[129] = 3;
        }
        // Also cut off in the middle of a block.
        data.truncate(data.len() - (random() % 64) as usize);
        match Edid::parse(&data) {
            Ok(edid) => assert!(edid.modes.len() <= 64 && edid.name().len() <= 13),
            Err(e) => assert_eq!(e, EdidError::TooShort),
        }
    }
}
