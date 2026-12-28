use fe_bcm::firmware::tags;
use fe_bcm::{ChannelOrder, Display, Error, ModeRequest, Size};

use crate::edid::monitor;
use crate::firmware::QEMU_FB_BASE;
use crate::mailbox::{board, emulator};

#[test]
fn a_frame_buffer_in_the_emulator() {
    let (_, fw, mb) = emulator();
    let display = Display::new(&mb);
    // No EDID there: the size of the firmware is the native one.
    assert_eq!(
        display.native_size(),
        Ok(Size {
            width: 640,
            height: 480
        })
    );
    let fb = display.set_mode(&ModeRequest::new(1280, 720)).unwrap();
    assert_eq!(fb.base, u64::from(QEMU_FB_BASE));
    assert_eq!((fb.width, fb.height, fb.pitch), (1280, 720, 5120));
    assert_eq!(fb.buffers, 2);
    assert_eq!(fb.size, 5120 * 1440);
    assert!(!fb.red_blue_swapped);
    let info = fb.info();
    assert_eq!((info.stride, info.size, info.flags), (5120, 5120 * 720, 0));
    assert_eq!(fb.offset_of(1), 5120 * 720);
    {
        let s = fw.state();
        // Order 0 is what gives 0xAARRGGBB in QEMU, whose default is 1.
        assert_eq!((s.pixel_order, s.alpha, s.bpp), (0, 2, 32));
    }

    assert_eq!(display.flip(&fb, 1), Ok(()));
    assert_eq!(fw.state().yoffset, 720);
    assert_eq!(display.flip(&fb, 0), Ok(()));
    assert_eq!(fw.state().yoffset, 0);
    assert_eq!(display.flip(&fb, 2), Err(Error::InvalidArgument));
    assert_eq!(display.blank(true), Ok(()));
    assert_eq!(fw.state().blanked, 1);
    assert_eq!(display.blank(false), Ok(()));
    assert_eq!(display.release(), Ok(()));

    // Switching the size later.
    let fb = display.set_mode(&ModeRequest::new(1024, 600)).unwrap();
    assert_eq!((fb.width, fb.height, fb.buffers), (1024, 600, 2));
}

#[test]
fn a_tall_mode_gets_one_buffer_in_the_emulator() {
    let (_, _, mb) = emulator();
    // QEMU limits the virtual height to 2560 lines.
    let fb = Display::new(&mb)
        .set_mode(&ModeRequest::new(1920, 1440))
        .unwrap();
    assert_eq!(fb.buffers, 1);
    assert!(fb.size >= u64::from(fb.pitch) * 1440);
}

#[test]
fn the_board_keeps_its_own_channel_order() {
    let (_, fw, mb) = board();
    let display = Display::new(&mb);
    let fb = display.set_mode(&ModeRequest::new(1920, 1080)).unwrap();
    assert_eq!(fb.base, 0x3E00_0000, "bus address taken back");
    assert!(!fb.red_blue_swapped);
    assert!(!fw.state().tags.contains(&tags::FB_SET_PIXEL_ORDER));

    fw.state().command_line = "a bcm2708_fb.fbswap=0 b".into();
    let fb = display.set_mode(&ModeRequest::new(1920, 1080)).unwrap();
    assert!(fb.red_blue_swapped);

    let request = ModeRequest {
        order: ChannelOrder::Rgb,
        ..ModeRequest::new(1920, 1080)
    };
    assert!(display.set_mode(&request).unwrap().red_blue_swapped);
    assert_eq!(fw.state().pixel_order, 1);
}

#[test]
fn no_room_for_two_buffers() {
    let (_, fw, mb) = board();
    fw.state().alloc_limit = Some(1920 * 1080 * 4);
    let fb = Display::new(&mb)
        .set_mode(&ModeRequest::new(1920, 1080))
        .unwrap();
    assert_eq!(fb.buffers, 1);
    fw.state().alloc_limit = Some(1000);
    assert_eq!(
        Display::new(&mb).set_mode(&ModeRequest::new(1920, 1080)),
        Err(Error::Refused)
    );
}

#[test]
fn two_buffers_refused_in_another_way() {
    let (_, fw, mb) = board();
    let display = Display::new(&mb);
    let request = ModeRequest::new(1920, 1080);
    // An error code for the whole message.
    fw.state().reject_above = Some((1920 * 1080 * 4, false));
    assert_eq!(display.set_mode(&request).unwrap().buffers, 1);
    // A buffer that is smaller than the mode needs.
    fw.state().reject_above = Some((1920 * 1080 * 4, true));
    assert_eq!(display.set_mode(&request).unwrap().buffers, 1);
}

#[test]
fn no_screen_is_said_clearly() {
    for size in [(0, 0), (16, 16)] {
        let (_, fw, mb) = board();
        fw.state().force_size = Some(size);
        let display = Display::new(&mb);
        assert_eq!(display.edid().err(), Some(Error::NotPresent));
        assert_eq!(display.native_size(), Err(Error::NotPresent));
        assert_eq!(
            display.set_mode(&ModeRequest::new(1280, 720)),
            Err(Error::NotPresent)
        );
    }
}

#[test]
fn the_native_size_comes_from_the_edid() {
    let (_, fw, mb) = board();
    fw.state().edid = monitor();
    let display = Display::new(&mb);
    let edid = display.edid().unwrap();
    assert_eq!(edid.name(), "Test 24");
    assert_eq!(edid.modes.len(), 8, "the extension block was read");
    assert_eq!(
        display.native_size(),
        Ok(Size {
            width: 1920,
            height: 1080
        })
    );
    // An extension that cannot be read does not spoil the base block.
    fw.state().edid.truncate(1);
    assert!(display.edid().unwrap().preferred.is_some());
}

#[test]
fn answers_that_cannot_be_true_are_refused() {
    let (_, fw, mb) = board();
    let display = Display::new(&mb);
    let request = ModeRequest::new(1280, 720);
    for (pitch, base, expected) in [
        (Some(100), None, Error::BadResponse),
        (Some(5121), None, Error::BadResponse),
        (Some(u32::MAX - 3), None, Error::BadResponse),
        (None, Some(0), Error::Refused),
        (None, Some(0xFFFF_F000), Error::BadResponse),
        // Larger than what was allocated.
        (Some(32_768), None, Error::BadResponse),
    ] {
        fw.state().bad_pitch = pitch;
        fw.state().bad_base = base;
        assert_eq!(
            display.set_mode(&request),
            Err(expected),
            "{pitch:?} {base:?}"
        );
    }
    for (w, h) in [(0, 720), (1280, 63), (5000, 720), (u32::MAX, u32::MAX)] {
        assert_eq!(
            display.set_mode(&ModeRequest::new(w, h)),
            Err(Error::InvalidArgument)
        );
    }
}

#[test]
fn the_panic_screen_can_be_set_up_without_sleeping() {
    let (_, _, mb) = board();
    let spin = mb.spin();
    let fb = Display::new(&spin)
        .set_mode(&ModeRequest::new(800, 600))
        .unwrap();
    assert_eq!(fb.width, 800);
}
