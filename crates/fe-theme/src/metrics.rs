//! Sizes in logical pixels.

/// Spacing, radii and control sizes of the interface, in logical pixels.
///
/// Multiply by the display scale when drawing. Heights grow with the chosen
/// font size and never shrink below the design values.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Metrics {
    /// Smallest spacing step, 4.
    pub space_1: f32,
    /// Two steps, 8. Space between related things.
    pub space_2: f32,
    /// Three steps, 12. Inner padding of controls and cards.
    pub space_3: f32,
    /// Four steps, 16. Window padding.
    pub space_4: f32,
    /// Six steps, 24. Between sections.
    pub space_6: f32,
    /// Eight steps, 32. Page margins.
    pub space_8: f32,
    /// Width of borders and separators.
    pub line: f32,
    /// Radius of small marks such as check boxes and tags.
    pub radius_small: f32,
    /// Radius of buttons, inputs and list rows.
    pub radius_control: f32,
    /// Radius of windows, cards, menus and dialogs.
    pub radius_window: f32,
    /// Height of buttons and inputs.
    pub control_height: f32,
    /// Height of compact controls in toolbars.
    pub control_height_small: f32,
    /// Height of a list or table row.
    pub row_height: f32,
    /// Height of a menu entry.
    pub menu_row_height: f32,
    /// Height of a window title bar.
    pub title_height: f32,
    /// Height of the bar at the bottom of the screen.
    pub bar_height: f32,
    /// Usual width of a side bar.
    pub sidebar_width: f32,
    /// Icons in text and lists.
    pub icon_small: f32,
    /// Icons on buttons and in toolbars.
    pub icon: f32,
    /// Icons that stand alone.
    pub icon_large: f32,
    /// Width of the focus ring.
    pub focus_width: f32,
    /// Distance between a control and its focus ring.
    pub focus_gap: f32,
    /// Width of a scroll bar.
    pub scrollbar_width: f32,
    /// Shortest scroll bar thumb.
    pub scrollbar_min_thumb: f32,
    /// Width of a switch.
    pub switch_width: f32,
    /// Height of a switch. It has fully round ends.
    pub switch_height: f32,
    /// Side of a check box or radio button.
    pub check_size: f32,
    /// Width of a window title bar button.
    pub title_button: f32,
}

impl Metrics {
    /// The metrics for a text size factor, 1.0 being 13 pixel body text.
    pub(crate) fn scaled(factor: f32) -> Metrics {
        // Round to even numbers so that centred things stay on whole pixels.
        let grow = |v: f32| 2.0 * libm::roundf(v * factor.max(1.0) / 2.0);
        Metrics {
            space_1: 4.0,
            space_2: 8.0,
            space_3: 12.0,
            space_4: 16.0,
            space_6: 24.0,
            space_8: 32.0,
            line: 1.0,
            radius_small: 4.0,
            radius_control: 6.0,
            radius_window: 10.0,
            control_height: grow(30.0),
            control_height_small: grow(24.0),
            row_height: grow(32.0),
            menu_row_height: grow(28.0),
            title_height: grow(34.0),
            bar_height: grow(44.0),
            sidebar_width: grow(200.0),
            icon_small: 16.0,
            icon: 20.0,
            icon_large: 24.0,
            focus_width: 2.0,
            focus_gap: 2.0,
            scrollbar_width: 10.0,
            scrollbar_min_thumb: 28.0,
            switch_width: 36.0,
            switch_height: 20.0,
            check_size: grow(16.0),
            title_button: grow(28.0),
        }
    }
}

/// How long and how things move.
pub mod motion {
    /// Hover and press feedback, in milliseconds.
    pub const FAST_MS: u32 = 120;
    /// Menus, dialogs and windows, in milliseconds.
    pub const NORMAL_MS: u32 = 160;

    /// Cubic ease out of a progress from 0 to 1.
    pub fn ease_out(t: f32) -> f32 {
        if t.is_nan() {
            return 1.0;
        }
        let u = 1.0 - t.clamp(0.0, 1.0);
        1.0 - u * u * u
    }
}
