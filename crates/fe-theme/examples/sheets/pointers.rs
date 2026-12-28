//! Pointer shapes on light, dark and coloured ground.

use crate::common::{Kit, zoom};
use fe_gfx::{Color, Rect, Surface};
use fe_theme::{PointerShape, Theme, pointer};

pub fn sheets(kit: &mut Kit) -> Result<(), Box<dyn std::error::Error>> {
    let light = Theme::default();
    let dark = Theme::load("core-dark", "enamel", 13)?;
    let grounds = [
        light.colors.surface,
        dark.colors.surface,
        Color::hex(0x7A8894),
    ];
    let mut surface = Surface::new(11 * 76, 3 * 130);
    let mut canvas = surface.canvas();
    for (row, ground) in grounds.into_iter().enumerate() {
        let y = row as i32 * 130;
        canvas.fill_rect(Rect::new(0, y, 11 * 76, 130), ground);
        for (i, shape) in PointerShape::ALL.into_iter().enumerate() {
            let x = i as i32 * 76 + 6;
            let one = pointer(shape, 1.0, 0.1);
            canvas.blit(&one.image.image(), (x + 16) as f32, (y + 8) as f32);
            let two = pointer(shape, 2.0, 0.1);
            canvas.blit(&two.image.image(), x as f32, (y + 52) as f32);
        }
    }
    kit.save("pointers", &surface)?;
    let big = zoom(&surface, Rect::new(0, 0, 11 * 76 / 2 + 40, 48), 4);
    kit.save("pointers-zoom", &big)?;
    Ok(())
}
