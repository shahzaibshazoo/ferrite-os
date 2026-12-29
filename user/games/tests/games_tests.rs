//! Comprehensive engine + UI + dirty-cell + screenshot tests for Mines, Snake, and Blocks.

use fe_theme::{Accent, Theme, ThemeId};
use fe_ui::UiEvent;
use fe_ui::testing::{InputScript, TestApp, TestConfig};
use games::blocks::{ActivePiece, BOARD_W, BlocksGame, HIDDEN_ROWS, PieceKind, TOTAL_H};
use games::config::{GameKind, GamesConfig, MinesPreset};
use games::mines::{CellCover, MinesGame, MinesStatus, solve_without_guessing};
use games::snake::{LEVEL_NAMES, SnakeDir, SnakeGame, SnakeStatus};
use games::{GamesApp, app::PauseReason};

#[test]
fn config_roundtrip_and_records() {
    let mut cfg = GamesConfig {
        window_width: 1280,
        window_height: 720,
        last_game: GameKind::Blocks,
        mines_preset: MinesPreset::Custom,
        mines_custom_w: 14,
        mines_custom_h: 10,
        mines_custom_count: 25,
        mines_no_guess: true,
        ..GamesConfig::default()
    };
    assert!(cfg.record_mines_time(MinesPreset::Beginner, 18_400));
    assert!(!cfg.record_mines_time(MinesPreset::Beginner, 22_000));
    assert!(cfg.record_mines_time(MinesPreset::Beginner, 14_200));
    cfg.snake_wrap = true;
    cfg.snake_level = 3;
    assert!(cfg.record_snake_score(140));
    assert!(cfg.record_blocks_score(9_600, 34));

    let text = cfg.serialize();
    let parsed = GamesConfig::parse(&text);
    assert_eq!(parsed, cfg);
    assert_eq!(GameKind::parse("mines"), Some(GameKind::Mines));
    assert_eq!(GameKind::parse("snake"), Some(GameKind::Snake));
    assert_eq!(GameKind::parse("blocks"), Some(GameKind::Blocks));
}

#[test]
fn mines_safe_first_click_chording_flags_and_no_guess_solver() {
    // 1. Safe first click + 3x3 clear halo + verified no-guess solvability
    for seed in [11u64, 42, 99, 777] {
        let mut g = MinesGame::new(MinesPreset::Beginner, 9, 9, 10, true, seed);
        assert!(g.reveal_or_chord(4, 4));
        assert_eq!(g.status, MinesStatus::Playing);
        assert!(!g.cell(4, 4).mine);
        assert_eq!(g.cell(4, 4).adjacent, 0);
        assert!(g.no_guess_verified, "9x9 board should be no-guess verified");
        let mines_vec: Vec<bool> = g.cells.iter().map(|c| c.mine).collect();
        let (solvable, _) =
            solve_without_guessing(g.width, g.height, &mines_vec, g.mine_count, 4, 4);
        assert!(solvable);
    }

    // 2. Deterministic board: flag -> question -> hidden cycle + chording + win
    let mut g = MinesGame::new(MinesPreset::Custom, 5, 5, 2, false, 1);
    let mut layout = vec![false; 25];
    layout[0] = true; // (0, 0)
    layout[24] = true; // (4, 4)
    g.load_mine_layout_for_test(&layout);

    g.toggle_mark(0, 0);
    assert_eq!(g.cell(0, 0).cover, CellCover::Flagged);
    assert_eq!(g.mines_remaining(), 1);
    g.toggle_mark(0, 0);
    assert_eq!(g.cell(0, 0).cover, CellCover::Question);
    assert_eq!(g.mines_remaining(), 2);
    g.toggle_mark(0, 0);
    assert_eq!(g.cell(0, 0).cover, CellCover::Hidden);
    g.toggle_mark(0, 0); // Flag (0,0) again

    assert!(g.reveal_or_chord(1, 0));
    assert_eq!(g.cell(1, 0).adjacent, 1);
    // Chord (1,0): reveals (0,1), (1,1), (2,0), (2,1) and flood-fills!
    assert!(g.chord(1, 0));
    assert_eq!(g.status, MinesStatus::Won);
}

#[test]
fn snake_movement_growth_speed_walls_wrap_and_obstacles() {
    // 1. Walls mode hits top wall cleanly
    let mut s = SnakeGame::new(false, 0, 123);
    s.queue_dir(SnakeDir::Up);
    for _ in 0..10 {
        s.step_once();
    }
    assert_eq!(s.status, SnakeStatus::GameOver);

    // 2. Wrap-around mode crosses top edge without dying
    let mut w = SnakeGame::new(true, 0, 123);
    w.queue_dir(SnakeDir::Up);
    for _ in 0..6 {
        w.step_once();
    }
    assert_eq!(w.status, SnakeStatus::Playing);

    // 3. Eating food increases score, length, and speed; prevents instant 180 reversal
    let mut g = SnakeGame::new(false, 0, 55);
    let init_interval = g.step_interval_ms();
    let init_len = g.body.len();
    g.queue_dir(SnakeDir::Left); // opposite of Right -> ignored
    g.food = (7, 2);
    g.step_once();
    assert_eq!(g.dir, SnakeDir::Right);
    assert_eq!(g.apples_eaten, 1);
    assert_eq!(g.body.len(), init_len + 1);
    assert!(g.step_interval_ms() < init_interval);

    // 4. Obstacle levels contain actual interior obstacles
    for lvl in 1..LEVEL_NAMES.len() {
        let obs_game = SnakeGame::new(false, lvl, 7);
        assert!(obs_game.obstacles.iter().any(|&b| b));
    }
}

#[test]
fn blocks_bag_srs_kicks_hold_lock_delay_and_combo_scoring() {
    let mut b = BlocksGame::new(42);

    // 1. 7-piece bag invariant: first 7 spawned pieces are a permutation of all 7 kinds
    let mut seen = [false; 8];
    seen[b.active.kind.id() as usize] = true;
    for _ in 0..6 {
        b.hard_drop();
        seen[b.active.kind.id() as usize] = true;
    }
    assert!(
        (1..=7).all(|id| seen[id]),
        "7-bag must yield all 7 piece kinds"
    );

    // 2. Hold piece works once per lock and resets after hard drop
    let mut b2 = BlocksGame::new(99);
    let first = b2.active.kind;
    let next0 = b2.next_three()[0];
    assert!(b2.hold_piece());
    assert_eq!(b2.hold, Some(first));
    assert_eq!(b2.active.kind, next0);
    assert!(!b2.hold_piece(), "cannot hold twice before locking");
    b2.hard_drop();
    assert!(b2.hold_piece(), "hold unlocked after lock");

    // 3. SRS wall kick rotates I-piece off right wall
    let mut b3 = BlocksGame::new(7);
    b3.active = ActivePiece {
        kind: PieceKind::I,
        rot: 1,
        x: (BOARD_W as i32) - 3,
        y: (HIDDEN_ROWS as i32) + 4,
    };
    assert!(
        b3.rotate(true),
        "SRS wall kick must allow rotation near wall"
    );

    // 4. Lock delay waits 500ms and resets on move
    let mut b4 = BlocksGame::new(5);
    b4.active = b4.ghost_piece();
    assert!(b4.is_grounded());
    for _ in 0..3 {
        b4.tick(100);
    }
    assert_eq!(b4.lock_timer_ms, 300);
    assert!(b4.move_x(-1));
    assert_eq!(b4.lock_timer_ms, 0);
    for _ in 0..6 {
        b4.tick(100);
    }
    // Piece locked and new piece spawned at top
    assert!(b4.active.y < (HIDDEN_ROWS as i32) + 2);

    // 5. Quad clear + back-to-back scoring
    let mut b5 = BlocksGame::new(13);
    // Fill bottom 4 rows except column 0
    for y in (TOTAL_H - 4)..TOTAL_H {
        for x in 1..BOARD_W {
            b5.board[y * BOARD_W + x] = PieceKind::J.id();
        }
    }
    b5.active = ActivePiece {
        kind: PieceKind::I,
        rot: 3, // vertical at local x=1 -> board x = -1 + 1 = 0
        x: -1,
        y: (HIDDEN_ROWS as i32) + 2,
    };
    b5.hard_drop();
    assert_eq!(b5.lines, 4);
    assert!(b5.back_to_back);
    assert!(b5.score >= 800);
    assert!(b5.last_event.contains("Quad"));
}

#[test]
fn ui_dirty_cells_focus_pause_all_games_and_screenshots() {
    let shots_dir = std::env::var("GAMES_SHOTS_DIR").ok();
    let cfg = GamesConfig {
        window_width: 1280,
        window_height: 720,
        mines_preset: MinesPreset::Intermediate,
        mines_no_guess: true,
        snake_wrap: false,
        snake_level: 2,
        ..GamesConfig::default()
    };
    let app = GamesApp::new_deterministic(cfg, GameKind::Mines, 42, false);
    let mut test_app = TestApp::new(
        app,
        TestConfig::new(1280.0, 720.0).theme_id(ThemeId::CoreLight, Accent::default()),
    )
    .expect("create TestApp");

    // Initial frame inside TestApp::new builds all 16*16 = 256 cells
    assert_eq!(test_app.app().last_dirty_cells(), 256);

    // Idle second frame rebuilds ZERO cells (only changed cells are drawn!)
    test_app.step();
    assert_eq!(test_app.app().last_dirty_cells(), 0);

    // Reveal center cell + place two flags for visual screenshot
    test_app.app_mut().mines.reveal_or_chord(8, 8);
    test_app.app_mut().mines.toggle_mark(0, 0);
    test_app.app_mut().mines.toggle_mark(1, 0);
    test_app.app_mut().mines.toggle_mark(1, 0); // question mark
    test_app.app_mut().advance_ms(47_000);
    test_app.step();
    let changed = test_app.app().last_dirty_cells();
    assert!(
        changed > 0 && changed < 256,
        "only changed cells should redraw: got {changed}"
    );
    if let Some(ref dir) = shots_dir {
        test_app
            .save_png(&format!("{dir}/mines_light_1280.png"))
            .unwrap();
    }

    // Focus loss automatically pauses active game and freezes timer
    let t_before = test_app.app().mines.elapsed_ms;
    test_app.send_event(UiEvent::Focus(false));
    assert_eq!(test_app.app().pause_reason(), Some(PauseReason::FocusLost));
    test_app.app_mut().advance_ms(5_000);
    assert_eq!(test_app.app().mines.elapsed_ms, t_before);
    test_app.step();
    if let Some(ref dir) = shots_dir {
        test_app
            .save_png(&format!("{dir}/mines_paused_light_1280.png"))
            .unwrap();
    }

    // Resume and switch to Snake in Core Dark 1024x600
    test_app
        .run_script(
            &InputScript::new()
                .click_label("Resume")
                .set_theme(Theme::new(ThemeId::CoreDark, Accent::default(), 13))
                .resize(1024.0, 600.0)
                .shortcut("Ctrl+2"),
        )
        .unwrap();
    test_app.app_mut().snake.start();
    test_app.app_mut().advance_ms(520);
    test_app.app_mut().snake.queue_dir(SnakeDir::Down);
    test_app.app_mut().advance_ms(620);
    test_app.app_mut().snake.queue_dir(SnakeDir::Right);
    test_app.app_mut().advance_ms(220);
    test_app.step();
    assert_eq!(test_app.app().active_game(), GameKind::Snake);
    if let Some(ref dir) = shots_dir {
        test_app
            .save_png(&format!("{dir}/snake_dark_1024.png"))
            .unwrap();
    }

    // Switch to Blocks in Core Dark 1280x720, drop several pieces, hold one, and capture
    test_app
        .run_script(&InputScript::new().resize(1280.0, 720.0).shortcut("Ctrl+3"))
        .unwrap();
    {
        let b = &mut test_app.app_mut().blocks;
        b.move_x(-3);
        b.hard_drop();
        b.move_x(2);
        b.rotate(true);
        b.hard_drop();
        b.hold_piece();
        b.move_x(1);
        b.soft_drop();
        b.soft_drop();
        b.soft_drop();
    }
    test_app.step();
    assert_eq!(test_app.app().active_game(), GameKind::Blocks);
    if let Some(ref dir) = shots_dir {
        test_app
            .save_png(&format!("{dir}/blocks_dark_1280.png"))
            .unwrap();
    }

    // High-DPI scale 1.5 Blocks screenshot in Core Light
    let mut hi_app = TestApp::new(
        GamesApp::new_deterministic(
            GamesConfig {
                window_width: 1280,
                window_height: 720,
                ..GamesConfig::default()
            },
            GameKind::Blocks,
            77,
            false,
        ),
        TestConfig::new(1280.0, 720.0)
            .scale(1.5)
            .theme_id(ThemeId::CoreLight, Accent::default()),
    )
    .expect("create hi-dpi TestApp");
    {
        let b = &mut hi_app.app_mut().blocks;
        b.move_x(-2);
        b.hard_drop();
        b.hold_piece();
        b.soft_drop();
        b.soft_drop();
    }
    hi_app.step();
    if let Some(ref dir) = shots_dir {
        hi_app
            .save_png(&format!("{dir}/blocks_light_scale15.png"))
            .unwrap();
    }
}

#[test]
fn review_regressions_mines_clock_opaque_pause_and_min_size() {
    // 1. Mines real-time clock must advance full 250 ms intervals (no 100 ms clamp)
    let mut cfg = GamesConfig {
        snake_level: 2,
        ..GamesConfig::default()
    };
    assert!(cfg.record_snake_score(420));
    assert_eq!(cfg.snake_level_best(2, false), 420);
    assert!(cfg.record_blocks_score(0, 12));
    assert_eq!(cfg.blocks_best_lines, 12);

    let mut app = GamesApp::new_deterministic(cfg, GameKind::Mines, 42, false);
    app.mines.reveal_or_chord(4, 4);
    assert_eq!(app.mines.status, games::mines::MinesStatus::Playing);
    app.advance_ms(250);
    app.advance_ms(250);
    assert_eq!(app.mines.elapsed_ms, 500);

    // 2. Degenerate Mines helper inputs must not panic
    assert!(games::mines::neighbors(0, 0, 0, 0).is_empty());
    assert!(!games::mines::solve_without_guessing(0, 0, &[], 0, 0, 0).0);
    assert!(!games::mines::solve_without_guessing(3, 3, &[false; 4], 1, 0, 0).0);

    // 3. Blocks sidebar buttons stay strictly inside window bounds at min_size 760x520
    let blocks_app =
        GamesApp::new_deterministic(GamesConfig::default(), GameKind::Blocks, 99, false);
    let mut ta = TestApp::new(
        blocks_app,
        TestConfig {
            width: 760.0,
            height: 520.0,
            ..TestConfig::default()
        },
    )
    .unwrap();
    ta.step();
    for label in ["Rotate", "Hold", "Drop"] {
        let r = ta
            .widget_rect(label)
            .unwrap_or_else(|| panic!("missing Blocks sidebar button {label}"));
        assert!(
            r.bottom() <= 520.0 - 26.0,
            "Blocks button {label} bottom {} overflows footer at 760x520",
            r.bottom()
        );
    }
}
