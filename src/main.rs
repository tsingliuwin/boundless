//! boundless — an Excalidraw-style infinite whiteboard on GPUI,
//! with OpenAI-compatible AI text generation.

// Windows-subsystem binary: no console window alongside the app, in any
// build. A console-subsystem exe pops a black terminal when launched from
// Explorer/`start` (debug builds included), which users read as a bug.
// Diagnostics don't rely on stderr: panics append to ~/.boundless/panic.log
// and agent runs to ~/.boundless/agent-logs/*.jsonl.
#![windows_subsystem = "windows"]

use boundless::board::{
    ArrowTool, BoardView, BringForward, BringToFront, CancelOp, DeleteSelection, DiamondTool,
    EllipseTool, EraserTool, GotoNextPage, GotoPrevPage, HandTool, InsertImage, LineTool,
    OpenScene, OpenSettings, PasteImage, PenTool, PresentExit, PresentStart, Quit, RectTool, Redo,
    SaveScene, SelectTool, SendBackward, SendToBack, TextTool, ToggleAi, ToggleExplorer, Undo,
    ZoomIn, ZoomOut, ZoomReset,
};
use gpui::*;
// With the UI driver the window goes through gpui-kit's `open_window`, which
// wraps the view in this same Root itself.
#[cfg(not(feature = "driver"))]
use gpui_component::Root;

/// Append a diagnostic line to ~/.boundless/panic.log (best effort).
pub fn append_exit_diag(line: &str) {
    use std::io::Write;
    let path = boundless::ai::store::data_dir().join("panic.log");
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let _ = f.write_all(line.as_bytes());
    }
}

/// Waits for the main window to open and records a failure in the exit
/// diagnostics. Returns the waiting task: dropping it before the window is
/// up cancels the window.
fn open_main_window<F, T>(open: F, cx: &mut App) -> Task<()>
where
    F: std::future::Future<Output = Result<T>> + 'static,
{
    cx.spawn(async move |_| {
        if let Err(e) = open.await {
            append_exit_diag(&format!(
                "[exit-diag] failed to open the main window: {e:#}\n"
            ));
        }
    })
}

/// Install a process-wide panic hook that appends the panic message,
/// location, and backtrace to `~/.boundless/panic.log`. Panics inside GPUI's
/// event loop previously just made the window vanish (debug console closed /
/// release build), leaving nothing to diagnose.
fn install_panic_hook() {
    let log_path = boundless::ai::store::data_dir().join("panic.log");
    std::panic::set_hook(Box::new(move |info| {
        let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "unknown panic payload".to_string()
        };
        let thread = std::thread::current()
            .name()
            .unwrap_or("<unnamed>")
            .to_string();
        let location = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "<unknown>".to_string());
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let text = format!(
            "=== panic @ {} (thread: {thread}) ===
payload: {payload}
location: {location}
backtrace:
{}
",
            ts,
            std::backtrace::Backtrace::force_capture()
        );
        eprintln!("{text}");
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
        {
            use std::io::Write;
            let _ = f.write_all(text.as_bytes());
        }
    }));
}

fn main() {
    // Crash diagnostics: any panic on any thread appends to
    // ~/.boundless/panic.log (and stderr) so a "window just vanished" report
    // comes with a location and backtrace instead of nothing.
    install_panic_hook();
    boundless::platform::install_crash_logger();

    gpui_platform::application()
        .with_assets(boundless::icons::KitAssets)
        .run(|cx: &mut App| {
            // Initialize the gpui-component theme and global state. Must be called
            // early so Input/Button/etc. have their styling ready before the first
            // render.
            gpui_component::init(cx);

            // Apply the persisted theme preference (light / dark / system)
            // with the app's brand palette before any window opens.
            boundless::theme::init(cx);

            // Set the Dock/application icon at runtime (macOS). No-op on other
            // platforms; Windows embeds its icon via build.rs.
            boundless::platform::set_app_icon();

            // Register the embedded handwriting fonts: Excalifont (Excalidraw's
            // default) for Latin glyphs, plus Xiaolai (小赖字体, the same CJK
            // hand-drawn font Excalidraw falls back to) so Chinese text gets a
            // matching hand-drawn look via FontFallbacks instead of print-style
            // KaiTi. Xiaolai's en-US family name record is "Xiaolai".
            let embedded_fonts: Vec<std::borrow::Cow<'static, [u8]>> = vec![
                std::borrow::Cow::Borrowed(
                    include_bytes!("../assets/fonts/Excalifont.ttf").as_slice(),
                ),
                std::borrow::Cow::Borrowed(
                    include_bytes!("../assets/fonts/Xiaolai-Regular.ttf").as_slice(),
                ),
            ];
            if let Err(e) = cx.text_system().add_fonts(embedded_fonts) {
                eprintln!("failed to load embedded fonts: {e}");
            }

            // Tool bindings are single letters, so they must be disabled while an
            // input field (AI panel) has focus. gpui-component's Input uses the
            // "Input" key context, so "!Input" prevents tool shortcuts from firing
            // while typing.
            const CANVAS: &str = "Board && !Input";
            cx.bind_keys([
                // Ctrl-Q quits on Windows and Linux; the in-app menu bar's "退出"
                // item shows this as its shortcut. Harmless on macOS, where the
                // Cmd binding below is the one people press.
                KeyBinding::new("ctrl-q", Quit, None),
                // 编辑命令族：Ctrl 系是 Windows/Linux 的习惯，macOS 用户预期
                // Cmd 系（见下方单独注册的那一组，两系并存）。
                // E2E-007 曾抓到「Cmd-Z 无绑定」：撤销只能用 Ctrl-Z。
                KeyBinding::new("ctrl-z", Undo, Some("Board")),
                KeyBinding::new("ctrl-shift-z", Redo, Some("Board")),
                KeyBinding::new("ctrl-y", Redo, Some("Board")),
                KeyBinding::new("ctrl-s", SaveScene, Some("Board")),
                KeyBinding::new("ctrl-o", OpenScene, Some("Board")),
                // 插入图片：文件对话框。粘贴（ctrl-v / cmd-v）在剪贴板是
                // 图片时也能嵌入；两者都限定 CANVAS 上下文，不影响输入框。
                KeyBinding::new("ctrl-i", InsertImage, Some(CANVAS)),
                KeyBinding::new("ctrl-v", PasteImage, Some(CANVAS)),
                // Backspace first: where a menu lists the action's shortcut it
                // shows the binding registered last, and Delete reads better.
                KeyBinding::new("backspace", DeleteSelection, Some(CANVAS)),
                KeyBinding::new("delete", DeleteSelection, Some(CANVAS)),
                KeyBinding::new("escape", CancelOp, Some(CANVAS)),
                KeyBinding::new("ctrl-shift-]", BringToFront, Some(CANVAS)),
                KeyBinding::new("ctrl-shift-[", SendToBack, Some(CANVAS)),
                KeyBinding::new("ctrl-]", BringForward, Some(CANVAS)),
                KeyBinding::new("ctrl-[", SendBackward, Some(CANVAS)),
                KeyBinding::new("ctrl-=", ZoomIn, Some("Board")),
                KeyBinding::new("ctrl--", ZoomOut, Some("Board")),
                KeyBinding::new("ctrl-0", ZoomReset, Some("Board")),
                KeyBinding::new("ctrl-b", ToggleAi, Some("Board")),
                // Left explorer (workspace tree) toggle.
                KeyBinding::new("ctrl-e", ToggleExplorer, Some("Board")),
                // Standard settings shortcut (gear button in the menu bar /
                // the chat panel's model label open the same page).
                KeyBinding::new("ctrl-,", OpenSettings, Some("Board")),
                // Slide pages: flip while editing; full set while presenting
                // (direction keys / PageUp-Down / space advance, Esc exits).
                KeyBinding::new("pagedown", GotoNextPage, Some("Board")),
                KeyBinding::new("pageup", GotoPrevPage, Some("Board")),
                KeyBinding::new("f5", PresentStart, Some("Board")),
                KeyBinding::new("right", GotoNextPage, Some("Presenting")),
                KeyBinding::new("left", GotoPrevPage, Some("Presenting")),
                KeyBinding::new("pagedown", GotoNextPage, Some("Presenting")),
                KeyBinding::new("pageup", GotoPrevPage, Some("Presenting")),
                KeyBinding::new("space", GotoNextPage, Some("Presenting")),
                KeyBinding::new("escape", PresentExit, Some("Presenting")),
                KeyBinding::new("v", SelectTool, Some(CANVAS)),
                KeyBinding::new("h", HandTool, Some(CANVAS)),
                KeyBinding::new("r", RectTool, Some(CANVAS)),
                KeyBinding::new("d", DiamondTool, Some(CANVAS)),
                KeyBinding::new("o", EllipseTool, Some(CANVAS)),
                KeyBinding::new("a", ArrowTool, Some(CANVAS)),
                KeyBinding::new("l", LineTool, Some(CANVAS)),
                KeyBinding::new("p", PenTool, Some(CANVAS)),
                KeyBinding::new("t", TextTool, Some(CANVAS)),
                KeyBinding::new("e", EraserTool, Some(CANVAS)),
            ]);
            // The Cmd set, for macOS. It is registered nowhere else: on
            // Windows and Linux that modifier is the Windows-logo or Super
            // key, which nobody presses for these. A registered binding nobody
            // can reach would still be read as the action's shortcut where a
            // tooltip badge looks one up (撤销 would show as Win+Z).
            if cfg!(target_os = "macos") {
                cx.bind_keys([
                    // Cmd-Q quits from anywhere (no context), matching the macOS
                    // app convention. The menu item "退出 Boundless" picks this
                    // binding up automatically for its key-equivalent display.
                    KeyBinding::new("cmd-q", Quit, None),
                    KeyBinding::new("cmd-z", Undo, Some("Board")),
                    KeyBinding::new("cmd-shift-z", Redo, Some("Board")),
                    KeyBinding::new("cmd-s", SaveScene, Some("Board")),
                    KeyBinding::new("cmd-o", OpenScene, Some("Board")),
                    KeyBinding::new("cmd-i", InsertImage, Some(CANVAS)),
                    KeyBinding::new("cmd-v", PasteImage, Some(CANVAS)),
                    KeyBinding::new("cmd-shift-]", BringToFront, Some(CANVAS)),
                    KeyBinding::new("cmd-shift-[", SendToBack, Some(CANVAS)),
                    KeyBinding::new("cmd-]", BringForward, Some(CANVAS)),
                    KeyBinding::new("cmd-[", SendBackward, Some(CANVAS)),
                    KeyBinding::new("cmd-=", ZoomIn, Some("Board")),
                    KeyBinding::new("cmd--", ZoomOut, Some("Board")),
                    KeyBinding::new("cmd-0", ZoomReset, Some("Board")),
                    KeyBinding::new("cmd-b", ToggleAi, Some("Board")),
                    KeyBinding::new("cmd-e", ToggleExplorer, Some("Board")),
                    KeyBinding::new("cmd-,", OpenSettings, Some("Board")),
                ]);
            }

            // Application main menu. Besides being the conventional place for
            // File/Edit/View commands, an app with an actual menu bar makes macOS
            // slide the menu bar back in when the cursor hits the top of the screen
            // in native fullscreen — without it the menu bar stays hidden (GPUI's
            // platform layer sets no presentation options, so we rely on having
            // menu items for the system's auto-show to kick in).
            cx.on_action(|_: &Quit, cx| cx.quit());
            // The first menu is the application menu; macOS renames it to the app
            // name and bolds it, and GPUI auto-injects nothing, so Quit is listed
            // explicitly. The content menus are shared with the in-app bar.
            cx.set_menus(
                std::iter::once(Menu {
                    name: "Boundless".into(),
                    disabled: false,
                    items: vec![MenuItem::action("退出 Boundless", Quit)],
                })
                .chain(boundless::board::app_menus())
                .collect::<Vec<_>>(),
            );
            // The same menus feed the in-app `AppMenuBar` used on Windows/Linux,
            // which reads them from gpui-component's global state rather than
            // through `cx.set_menus`. Registered here, before any window opens, so
            // the bar is populated on its first frame.
            gpui_component::GlobalState::global_mut(cx).set_app_menus(
                boundless::board::app_menus()
                    .into_iter()
                    .map(Menu::owned)
                    .collect(),
            );

            // Remove leftover `.old` files/dirs from a previous in-place update
            // (applied on the last run before restart). Best-effort, before any
            // window opens.
            boundless::updater::cleanup_old();

            let bounds = Bounds::centered(None, size(px(1440.0), px(900.0)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("Boundless".into()),
                    // Transparent titlebar + full-size content view: the canvas
                    // extends to the top of the window and the traffic lights
                    // float over it, so there's no separate title strip cutting
                    // the toolbar off from the top edge.
                    appears_transparent: true,
                    ..Default::default()
                }),
                // A driver run can keep its window off the desktop, so a script
                // can be run while someone is using the machine: the driver
                // sends its events in-process and reads frames back without
                // the window ever showing.
                #[cfg(feature = "driver")]
                show: std::env::var_os("BOUNDLESS_DRIVER_HIDDEN").is_none(),
                ..Default::default()
            };
            // boundless is a single-window app, but macOS leaves the process
            // running in the Dock after the last window closes (GPUI doesn't
            // implement applicationShouldTerminateAfterLastWindowClosed). Quit
            // when the window is about to close so the red traffic light
            // actually exits the process.
            let on_should_close = |window: &mut Window, cx: &mut App| {
                window.on_window_should_close(cx, |_, cx| {
                    // Flush an autosave-pending board before quitting so
                    // the last tick's edits can't be lost.
                    cx.update_global::<boundless::board::ActiveBoardHandle, _>(|handle, cx| {
                        handle.0.update(cx, |board, _cx| board.save_if_dirty()).ok();
                    });
                    eprintln!("[exit-diag] window should_close requested -> quitting");
                    boundless::ai::log::log_error("window should_close requested -> quitting");
                    cx.quit();
                    true
                });
            };
            // The window opens on a later turn of the event loop and the call
            // hands back a task: dropping one that has not finished cancels the
            // window, so the task outlives this closure.
            #[cfg(not(feature = "driver"))]
            let open = open_main_window(
                cx.open_window(options, move |window, cx| {
                    on_should_close(window, cx);
                    // Wrap the board in a gpui-component Root so the AI panel's
                    // Input/Button components have theme, focus management, and
                    // overlay layers (notifications/dialogs) available.
                    let view: AnyView = cx.new(|cx| BoardView::new(window, cx)).into();
                    cx.new(|cx| Root::new(view, window, cx))
                }),
                cx,
            );
            // gpui-kit's `open_window` wraps the view in the same component
            // Root and registers the window with its UI driver, which starts
            // only when GPUI_KIT_DRIVER asks for it (scripts/driver/smoke.txt).
            #[cfg(feature = "driver")]
            let open = open_main_window(
                gpui_kit::open_window(options, cx, move |window, cx| {
                    on_should_close(window, cx);
                    cx.new(|cx| BoardView::new(window, cx))
                }),
                cx,
            );
            open.detach();
            cx.activate(true);
        });
}
