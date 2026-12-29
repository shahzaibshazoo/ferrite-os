use fe_ui::testing::{InputScript, TestApp, TestConfig, TestError};
use fe_ui::{
    Accent, App, Appearance, Family, FontSet, Id, Modifiers, ScrollOptions, ScrollState, Size,
    Theme, ThemeId, Ui, UiEvent, key,
};

fn plex_fonts() -> FontSet {
    let mut fonts = FontSet::new();
    let regular: &[u8] = include_bytes!("../../../third_party/fonts/plex/IBMPlexSans-Regular.ttf");
    let semibold: &[u8] =
        include_bytes!("../../../third_party/fonts/plex/IBMPlexSans-SemiBold.ttf");
    let _ = fonts.add(Family::Sans, regular);
    let _ = fonts.add(Family::Sans, semibold);
    fonts
}

#[test]
fn focus_keyboard_vs_pointer_and_shift_tab_reverse_cycle() {
    #[derive(Default)]
    struct FocusApp {
        btn_ids: Vec<Id>,
        clicks: [u32; 3],
        clear_next: bool,
    }

    impl App for FocusApp {
        fn update(&mut self, ui: &mut Ui<'_>) {
            self.btn_ids.clear();
            if self.clear_next {
                ui.clear_focus();
                self.clear_next = false;
            }
            for (i, label) in ["First", "Second", "Third"].iter().enumerate() {
                let r = ui.button(label);
                self.btn_ids.push(r.id);
                if r.clicked {
                    self.clicks[i] += 1;
                }
            }
        }
    }

    let cfg = TestConfig::new(320.0, 240.0).fonts(plex_fonts());
    let mut app = TestApp::new(FocusApp::default(), cfg).expect("app builds");
    let ids = app.app().btn_ids.clone();
    assert_eq!(app.focused_id(), None);

    // Tab focuses First with keyboard focus ring active.
    app.press_key(key::KEY_TAB, Modifiers::NONE);
    assert_eq!(app.focused_id(), Some(ids[0]));
    assert!(app.is_keyboard_focused(ids[0]));

    // Shift+Tab wraps backward from First -> Third.
    app.press_key(
        key::KEY_TAB,
        Modifiers {
            shift: true,
            ..Modifiers::NONE
        },
    );
    assert_eq!(app.focused_id(), Some(ids[2]));
    assert!(app.is_keyboard_focused(ids[2]));

    // Enter activates focused button Third.
    app.press_key(key::KEY_ENTER, Modifiers::NONE);
    assert_eq!(app.app().clicks, [0, 0, 1]);

    // Clicking Second focuses it WITHOUT keyboard focus ring.
    app.click_label("Second").expect("second button");
    assert_eq!(app.focused_id(), Some(ids[1]));
    assert!(!app.is_keyboard_focused(ids[1]));
    assert_eq!(app.app().clicks, [0, 1, 1]);

    // clear_focus clears focused widget.
    app.app_mut().clear_next = true;
    app.step();
    assert_eq!(app.focused_id(), None);

    // find_by_kind and find_by_id work on active window.
    assert_eq!(app.find_by_kind("button").len(), 3);
    assert_eq!(
        app.find_by_id(ids[1]).map(|w| w.label.as_str()),
        Some("Second")
    );
}

#[test]
fn appearance_themes_clipboard_configure_triple_click_and_shift_wheel() {
    #[derive(Default)]
    struct IntegrationApp {
        appearance_events: u32,
        configure_sizes: Vec<(f32, f32)>,
        pasted: String,
        triple_clicks: u32,
        right_clicks: u32,
        double_clicks: u32,
        shortcuts: u32,
        scroll: ScrollState,
    }

    impl App for IntegrationApp {
        fn update(&mut self, ui: &mut Ui<'_>) {
            if let Some(clip) = ui.input().clipboard_received.as_deref() {
                self.pasted = String::from(clip);
            }
            if ui.shortcut("Ctrl+Shift+S") {
                self.shortcuts += 1;
                ui.set_clipboard("copied-payload");
            }

            let target = ui.button("Target");
            if target.double_clicked {
                self.double_clicks += 1;
            }
            if target.secondary_clicked {
                self.right_clicks += 1;
            }
            if target.hovered
                && ui.input().pointer.primary_released()
                && ui.input().pointer.clicks >= 3
            {
                self.triple_clicks += 1;
            }

            let scroll_id = ui.make_id("hscroll");
            self.scroll = ui.scroll_area_with(
                scroll_id,
                Size::new(240.0, 90.0),
                ScrollOptions::both().kinetic(false).content_width(600.0),
                |ui| {
                    for i in 0..8 {
                        ui.label(&format!("Wide row {i}"));
                    }
                },
            );
        }

        fn on_event(&mut self, event: &UiEvent) {
            if let UiEvent::Configure { width, height, .. } = event {
                self.configure_sizes.push((*width, *height));
            }
        }

        fn on_appearance_changed(&mut self, _appearance: &Appearance) {
            self.appearance_events += 1;
        }
    }

    let cfg = TestConfig::new(360.0, 260.0)
        .theme_id(ThemeId::CoreLight, Accent::Enamel)
        .fonts(plex_fonts());
    let mut app = TestApp::new(IntegrationApp::default(), cfg).expect("app builds");
    let light_corner = app.surface().pixel(2, 2).expect("pixel exists");

    // Verify partial damage on small hover/click change.
    let target_center = app.find_by_label("Target").expect("target").center();
    app.move_to(target_center.x, target_center.y);
    assert!(app.assert_damage_matches_full().is_ok());

    // Triple click, double click, right click, clipboard, shortcut, resize via InputScript.
    let dark_appearance = Appearance {
        theme: String::from("core-dark"),
        accent: String::from("copper"),
        scale_percent: 150,
        reduce_motion: true,
        ..Appearance::default()
    };

    let script = InputScript::new()
        .double_click_at(target_center.x, target_center.y)
        .triple_click_at(target_center.x, target_center.y)
        .right_click_at(target_center.x, target_center.y)
        .set_clipboard("from-compositor")
        .shortcut("Ctrl+Shift+S")
        .resize(420.0, 300.0)
        .apply_appearance(dark_appearance);
    app.run_script(&script).expect("script runs");

    assert!(app.app().double_clicks >= 1);
    assert_eq!(app.app().triple_clicks, 1);
    assert_eq!(app.app().right_clicks, 1);
    assert_eq!(app.app().pasted, "from-compositor");
    assert_eq!(app.app().shortcuts, 1);
    assert_eq!(app.app().configure_sizes, vec![(420.0, 300.0)]);
    assert_eq!(app.app().appearance_events, 1);
    assert_eq!(app.theme_ctx().theme.id, ThemeId::CoreDark);
    assert_eq!(app.theme_ctx().theme.accent, Accent::Copper);
    assert_eq!(app.theme_ctx().scale, 1.5);
    assert!(app.theme_ctx().reduce_motion);
    assert_eq!(app.surface().width_px(), 630);
    assert_eq!(app.surface().height_px(), 450);

    let dark_corner = app.surface().pixel(2, 2).expect("dark pixel");
    assert_ne!(
        light_corner, dark_corner,
        "CoreDark surface color must differ from CoreLight"
    );

    // Verify HighContrast theme renders distinct surface/palette and matches full damage.
    app.set_theme(Theme::new(ThemeId::HighContrast, Accent::Enamel, 13));
    let hc_corner = app.surface().pixel(2, 2).expect("hc pixel");
    assert_ne!(hc_corner, light_corner);
    assert!(app.assert_damage_matches_full().is_ok());

    // Trigger shortcut again to verify last_clipboard_written helper.
    app.press_shortcut("Ctrl+Shift+S")
        .expect("shortcut succeeds");
    assert_eq!(app.last_clipboard_written(), Some("copied-payload"));
    assert_eq!(
        app.press_shortcut("Invalid+???+Key"),
        Err(TestError::InvalidShortcut(String::from("Invalid+???+Key")))
    );

    // Verify Shift+wheel scrolls horizontally.
    app.move_to(120.0, 95.0);
    app.scroll_with_modifiers(
        0.0,
        -48.0,
        Modifiers {
            shift: true,
            ..Modifiers::NONE
        },
    );
    app.step();
    assert!(
        app.app().scroll.offset.x >= 47.0,
        "Shift+wheel should scroll horizontally: {}",
        app.app().scroll.offset.x
    );
}

#[test]
fn popup_and_dialog_opened_inside_scroll_area_are_clickable_outside_viewport() {
    use fe_ui::{DialogSpec, PopupSpec, RectF};

    #[derive(Default)]
    struct ScrollOverlayApp {
        show_popup: bool,
        show_dialog: bool,
        scroll_rect: RectF,
        popup_clicks: u32,
        dialog_clicks: u32,
    }

    impl App for ScrollOverlayApp {
        fn update(&mut self, ui: &mut Ui<'_>) {
            let scroll_id = ui.make_id("narrow_scroll");
            let avail = ui.available_rect();
            self.scroll_rect = RectF::new(avail.x, avail.y, 180.0, 72.0);
            ui.scroll_area(scroll_id, Size::new(180.0, 72.0), |ui| {
                let anchor = ui.button("Anchor").rect;
                if self.show_popup {
                    let pop_id = ui.make_id("scroll_popup");
                    ui.popup(
                        PopupSpec {
                            id: pop_id,
                            anchor: RectF::new(
                                anchor.x,
                                self.scroll_rect.bottom() - 4.0,
                                120.0,
                                24.0,
                            ),
                            size: Size::new(160.0, 120.0),
                            label: String::from("Menu"),
                        },
                        |ui| {
                            ui.space(48.0);
                            if ui.button("Popup Action").clicked {
                                self.popup_clicks += 1;
                            }
                        },
                    );
                }
                if self.show_dialog {
                    let dlg_id = ui.make_id("scroll_dialog");
                    ui.dialog(
                        DialogSpec {
                            id: dlg_id,
                            title: String::from("Confirm"),
                            size: Size::new(240.0, 140.0),
                            modal: true,
                            native_window: false,
                        },
                        |ui| {
                            if ui.button("Dialog Confirm").clicked {
                                self.dialog_clicks += 1;
                            }
                        },
                    );
                }
            });
        }
    }

    let cfg = TestConfig::new(480.0, 360.0).fonts(plex_fonts());
    let mut app = TestApp::new(
        ScrollOverlayApp {
            show_popup: true,
            ..ScrollOverlayApp::default()
        },
        cfg,
    )
    .expect("app builds");
    app.drain_repaints(4);

    let scroll_rect = app.app().scroll_rect;
    let popup_btn = app
        .find_by_label("Popup Action")
        .expect("popup button exists")
        .rect;
    assert!(
        popup_btn.y > scroll_rect.bottom(),
        "popup button ({popup_btn:?}) must lie outside scroll viewport ({scroll_rect:?})"
    );
    app.click_at(popup_btn.center().x, popup_btn.center().y);
    assert_eq!(app.app().popup_clicks, 1);

    // Switch to a modal dialog opened from inside the same scroll area.
    app.app_mut().show_popup = false;
    app.app_mut().show_dialog = true;
    app.step();
    app.drain_repaints(4);

    let dlg_btn = app
        .find_by_label("Dialog Confirm")
        .expect("dialog button exists")
        .rect;
    assert!(
        dlg_btn.y > scroll_rect.bottom(),
        "dialog button ({dlg_btn:?}) must lie outside scroll viewport ({scroll_rect:?})"
    );
    app.click_at(dlg_btn.center().x, dlg_btn.center().y);
    assert_eq!(app.app().dialog_clicks, 1);
}

#[test]
fn modal_dialog_suppresses_background_focus_and_keyboard_activation() {
    use fe_ui::DialogSpec;

    #[derive(Default)]
    struct ModalFocusApp {
        modal_open: bool,
        force_bg_focus: Option<Id>,
        bg_btn_id: Id,
        bg_list_id: Id,
        bg_scroll_id: Id,
        bg_clicks: u32,
        bg_selected: usize,
        bg_scroll: ScrollState,
        modal_clicks: u32,
    }

    impl App for ModalFocusApp {
        fn update(&mut self, ui: &mut Ui<'_>) {
            if let Some(target) = self.force_bg_focus.take() {
                ui.request_keyboard_focus(target);
            }

            let bg_btn = ui.button("Background Action");
            self.bg_btn_id = bg_btn.id;
            if bg_btn.clicked {
                self.bg_clicks += 1;
            }

            self.bg_list_id = ui.make_id("bg_list");
            ui.navigate_list(self.bg_list_id, &mut self.bg_selected, 20, 5);

            self.bg_scroll_id = ui.make_id("bg_scroll");
            self.bg_scroll = ui.scroll_area_with(
                self.bg_scroll_id,
                Size::new(220.0, 80.0),
                ScrollOptions::vertical()
                    .kinetic(false)
                    .keyboard_scroll(true),
                |ui| {
                    for i in 0..16 {
                        ui.label(&format!("Row {i}"));
                    }
                },
            );

            if self.modal_open {
                let dlg_id = ui.make_id("modal_guard");
                ui.dialog(
                    DialogSpec {
                        id: dlg_id,
                        title: String::from("Modal"),
                        size: Size::new(220.0, 120.0),
                        modal: true,
                        native_window: false,
                    },
                    |ui| {
                        if ui.button("Modal Ok").clicked {
                            self.modal_clicks += 1;
                        }
                    },
                );
            }
        }
    }

    let cfg = TestConfig::new(400.0, 320.0).fonts(plex_fonts());
    let mut app = TestApp::new(ModalFocusApp::default(), cfg).expect("app builds");

    // Baseline: Tab focuses background button and Enter activates it.
    app.press_key(key::KEY_TAB, Modifiers::NONE);
    let bg_btn_id = app.app().bg_btn_id;
    let bg_list_id = app.app().bg_list_id;
    let bg_scroll_id = app.app().bg_scroll_id;
    assert_eq!(app.focused_id(), Some(bg_btn_id));
    app.press_key(key::KEY_ENTER, Modifiers::NONE);
    assert_eq!(app.app().bg_clicks, 1);

    // Opening the modal clears background focus and blocks Enter/Space on background controls.
    app.app_mut().modal_open = true;
    app.step();
    app.drain_repaints(4);
    assert_eq!(app.focused_id(), None);
    app.press_key(key::KEY_ENTER, Modifiers::NONE);
    app.press_key(key::KEY_SPACE, Modifiers::NONE);
    assert_eq!(app.app().bg_clicks, 1);

    // Even if background controls are focused programmatically while modal is active,
    // interact, navigate_list, and keyboard scroll remain suppressed.
    app.app_mut().force_bg_focus = Some(bg_btn_id);
    app.step();
    app.press_key(key::KEY_ENTER, Modifiers::NONE);
    app.press_key(key::KEY_SPACE, Modifiers::NONE);
    assert_eq!(app.app().bg_clicks, 1);

    app.app_mut().force_bg_focus = Some(bg_list_id);
    app.step();
    app.press_key(key::KEY_DOWN, Modifiers::NONE);
    app.press_key(key::KEY_PAGEDOWN, Modifiers::NONE);
    assert_eq!(app.app().bg_selected, 0);

    app.app_mut().force_bg_focus = Some(bg_scroll_id);
    app.step();
    app.press_key(key::KEY_PAGEDOWN, Modifiers::NONE);
    assert_eq!(app.app().bg_scroll.offset.y, 0.0);

    // Tab inside the modal focuses "Modal Ok" and Enter activates it.
    app.press_key(key::KEY_TAB, Modifiers::NONE);
    app.press_key(key::KEY_ENTER, Modifiers::NONE);
    assert_eq!(app.app().modal_clicks, 1);
    assert_eq!(app.app().bg_clicks, 1);
}
