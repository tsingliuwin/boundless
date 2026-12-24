//! BoardView: the infinite canvas — scene, camera, tools, selection,
//! text editing and the surrounding chrome (toolbar, style bar, zoom bar).

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::*;

use crate::ai::canvas_ops::{CanvasOp, CanvasOpError, CanvasOpOutcome, CanvasStyle};
use crate::ai::panel::AiPanel;
use crate::ai::store::{list_sessions, rebind_session_boards as store_rebind, SessionMeta};
use crate::camera::Camera;
use crate::history::History;
use crate::render::rough::{color_u32, ops_for_element, PaintOp};
use crate::render::wash::{WashCache, WashDraw};
use crate::render::{dot_grid, handle_rects, measure_text, point_handle_rects, ShapedTextLine};
use crate::scene::{
    pages::PageRatio, Brush, CanvasBrush, CanvasStroke, CanvasStrokeStyle, Element, ElementId,
    ElementKind, ElementStyle, FillStyle, LineType, PaperTexture, Scene, SceneFile, StrokeStyle,
    TextAlign, WBounds, WPoint, DEFAULT_FONT_SIZE, LINE_HEIGHT,
};
use crate::settings_page::SettingsPage;
use crate::text::{utf16_to_utf8, utf8_to_utf16, TextEditSession};
use crate::tools::{ActiveTool, DragState, PointTarget};
use crate::workspace::{self, Workspace};
use gpui_component::button::{Button, ButtonVariants, Toggle, ToggleGroup, ToggleVariants};
use gpui_component::description_list::DescriptionList;
use gpui_component::h_flex;
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::kbd::Kbd;
use gpui_component::list::ListItem;
use gpui_component::menu::{AppMenuBar, PopupMenu, PopupMenuItem};
use gpui_component::notification::Notification;
use gpui_component::popover::Popover;
use gpui_component::progress::Progress;
use gpui_component::separator::Separator;
use gpui_component::toolbar::Toolbar;
use gpui_component::tree::{Tree, TreeEntry, TreeEvent, TreeItem, TreeState};
use gpui_component::v_flex;
use gpui_component::ActiveTheme;
use gpui_component::Selectable;
use gpui_component::TitleBar;
use gpui_component::{Icon, IconName, Sizable, WindowExt};
// Registers a hand-rolled element (one with an id) so the UI driver can find
// it. The kit's own controls register themselves.
use gpui_base::TestSupportExt;

/// In-progress inline rename in the explorer: the workspace-relative path of
/// the board/folder being renamed and its kind.
struct ExplorerRename {
    rel: String,
    is_folder: bool,
}

/// 把 `iw×ih` 的图片适配进 `max_w×max_h`：保持宽高比、只缩不放。
/// 返回显示尺寸 (w, h)。U-BR-003 的被测纯函数。
pub(crate) fn fit_image(iw: f64, ih: f64, max_w: f64, max_h: f64) -> (f64, f64) {
    let (iw, ih) = (iw.max(1.0), ih.max(1.0));
    let k = (max_w / iw).min(max_h / ih).min(1.0);
    (iw * k, ih * k)
}

/// 工具栏填充样式按钮的样式变更：切样式，且「渐」在无底色时补一个
/// 天蓝底（渐变要有底色才有内容可渐变 —— 点下去立刻有可见效果）。
/// U-BR-002 的被测纯函数。
pub(crate) fn apply_fill_style(s: &mut ElementStyle, fs: crate::scene::FillStyle) {
    s.fill_style = fs;
    if fs == crate::scene::FillStyle::Gradient && s.background.is_none() {
        s.background = Some(0xa5d8ff);
    }
}

actions!(
    boundless,
    [
        /// 新建白板：丢弃当前画布，换一张全新的空白画布。
        NewBoard,
        Undo,
        Redo,
        SaveScene,
        OpenScene,
        DeleteSelection,
        CancelOp,
        ZoomIn,
        ZoomOut,
        ZoomReset,
        SelectTool,
        HandTool,
        RectTool,
        DiamondTool,
        EllipseTool,
        ArrowTool,
        LineTool,
        PenTool,
        TextTool,
        EraserTool,
        ToggleAi,
        BringToFront,
        SendToBack,
        BringForward,
        SendBackward,
        Quit,
        CheckForUpdates,
        /// 关于：打开版本信息对话框（帮助菜单 / 应用菜单）。
        About,
        GotoPrevPage,
        GotoNextPage,
        PresentStart,
        PresentExit,
        OpenSettings,
        ToggleExplorer,
        /// 插入图片：打开文件对话框选择 PNG/JPEG 等并嵌入当前画布。
        InsertImage,
        /// 粘贴：剪贴板为图片时嵌入画布；为图片文件路径时嵌入该文件。
        PasteImage,
        /// 插入位图画布：画布中央放置一块可水彩/飞白绘画的光栅画板。
        InsertCanvas,
    ]
);

/// The application's content menus (File / Edit / View / Help).
///
/// Returned fresh on every call because `Menu` is not `Clone`. Consumers live on
/// both sides of the platform split: macOS takes it through `cx.set_menus`, while
/// Windows/Linux register the same list as `OwnedMenu`s in
/// `gpui_component::GlobalState` for the in-app `AppMenuBar` to render.
///
/// Key hints are not spelled into the labels: the popup resolves each action's
/// keystroke from the keymap, so binding changes stay visible without edits here.
/// The leading application menu (macOS-only, renamed to the app name) is added by
/// the caller — it makes no sense as a menu inside the in-app bar.
pub fn app_menus() -> Vec<Menu> {
    vec![
        Menu::new("文件").items(vec![
            MenuItem::action("新建白板", NewBoard),
            MenuItem::action("打开场景…", OpenScene),
            MenuItem::action("保存场景", SaveScene),
            MenuItem::separator(),
            MenuItem::action("插入图片…", InsertImage),
            MenuItem::action("插入位图画布", InsertCanvas),
            MenuItem::separator(),
            MenuItem::action("退出 Boundless", Quit),
        ]),
        Menu::new("编辑").items(vec![
            MenuItem::action("撤销", Undo),
            MenuItem::action("重做", Redo),
        ]),
        Menu::new("视图").items(vec![
            MenuItem::action("放大", ZoomIn),
            MenuItem::action("缩小", ZoomOut),
            MenuItem::separator(),
            MenuItem::action("重置缩放", ZoomReset),
        ]),
        Menu::new("帮助").items(vec![
            MenuItem::action("检查更新", CheckForUpdates),
            MenuItem::action("关于", About),
        ]),
    ]
}

pub const SELECTION_COLOR: u32 = 0x4c9ffe;
const BG_COLOR: u32 = 0xffffff;
const GRID_COLOR: u32 = 0xcccccc;

/// Process-wide handle to the board view, for hooks that only receive
/// `&mut App` (the window-close handler in main.rs): they flush a dirty
/// board through it before quitting. Set in `BoardView::new`.
pub struct ActiveBoardHandle(pub WeakEntity<BoardView>);

impl gpui::Global for ActiveBoardHandle {}

pub struct EditingState {
    pub element_id: ElementId,
    pub session: TextEditSession,
    pub font_size: f64,
    pub font_family: String,
    pub wrap_width: Option<f64>,
    pub min_height: Option<f64>,
    /// Container the edited text is bound to (label); None = standalone.
    pub container_id: Option<ElementId>,
    pub text_align: TextAlign,
    /// True when the text element was created by this editing session.
    pub is_new: bool,
}

/// Which way to reorder the selection in the z-stack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayerOp {
    ToFront,
    ToBack,
    Forward,
    Backward,
}

/// An open right-click context menu: anchored at a screen position, with an
/// optional vertex target (when right-clicked on a vertex handle of a
/// selected line/arrow).
#[derive(Clone, Debug)]
pub struct ContextMenuState {
    pub position: Point<Pixels>,
    pub vertex: Option<usize>,
}

/// Progress / completion messages from the updater download task to the GPUI
/// `cx.spawn` that drains it.
enum DownloadMsg {
    /// 0.0..=1.0 of the artifact.
    Progress(f64),
    /// Final outcome: the verified artifact path on success, an error string on
    /// failure (download or signature verification).
    Done(std::result::Result<std::path::PathBuf, String>),
}

/// "当前时间：2026年9月4日 星期五" — pure so the format is unit-testable.
fn now_line() -> String {
    let now = chrono::Local::now();
    // %u = ISO weekday number (Mon=1 … Sun=7); avoids chrono's alloc feature.
    let wd = match now.format("%u").to_string().as_str() {
        "1" => "一",
        "2" => "二",
        "3" => "三",
        "4" => "四",
        "5" => "五",
        "6" => "六",
        _ => "日",
    };
    format!(
        "当前时间：{}年{}月{}日 星期{}",
        now.format("%Y"),
        now.format("%-m"),
        now.format("%-d"),
        wd
    )
}

/// E2E harness ground-truth log: when `$BOUNDLESS_E2E_LOG` points at a file,
/// key mouse/tool transitions append there so UI tests can see what the app
/// actually received (GPUI has no accessibility tree to introspect).
fn e2e_debug(msg: &str) {
    static PATH: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    let path = PATH.get_or_init(|| std::env::var("BOUNDLESS_E2E_LOG").ok().map(PathBuf::from));
    if let Some(p) = path {
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(p)
        {
            use std::io::Write as _;
            let _ = writeln!(
                f,
                "[{}] {}",
                chrono::Local::now().format("%H:%M:%S%.3f"),
                msg
            );
        }
    }
}

/// Fade-through-black: veil ramps to opaque over `in_ms`, holds, then ramps
/// out over `out_ms`. Derived per frame from `started`.
#[derive(Clone, Copy)]
struct FadeVeil {
    started: std::time::Instant,
    in_ms: u64,
    hold_ms: u64,
    out_ms: u64,
}

impl FadeVeil {
    /// 0..=1 veil opacity at `now`; None once the out ramp completes.
    fn opacity_at(&self, now: std::time::Instant) -> Option<f32> {
        let t = now.duration_since(self.started).as_millis() as u64;
        let end = self.in_ms + self.hold_ms + self.out_ms;
        if t >= end {
            return None;
        }
        let o = if t < self.in_ms {
            t as f32 / self.in_ms as f32
        } else if t < self.in_ms + self.hold_ms {
            1.0
        } else {
            1.0 - (t - self.in_ms - self.hold_ms) as f32 / self.out_ms as f32
        };
        Some(o.clamp(0.0, 1.0))
    }
}

/// One camera glide: lerp from -> to with smoothstep over `dur_ms`.
#[derive(Clone, Copy)]
struct PageAnim {
    from: Camera,
    to: Camera,
    started: std::time::Instant,
    dur_ms: u64,
}

pub struct BoardView {
    pub scene: Scene,
    pub camera: Camera,
    pub tool: ActiveTool,
    drag: DragState,
    pub selection: Vec<ElementId>,
    pub style: ElementStyle,
    /// Default font size for newly created text. Updated whenever the user
    /// picks a size in the style bar (Excalidraw-style "last used wins").
    text_font_size: f64,
    /// Default font family for newly created text.
    text_font_family: String,
    /// Default alignment for newly created text.
    text_align: TextAlign,
    history: History,
    editing: Option<EditingState>,
    draft: Option<Element>,
    canvas_bounds: Bounds<Pixels>,
    file_path: Option<PathBuf>,
    dirty: bool,
    notice: Option<String>,
    focus_handle: FocusHandle,
    ai_panel: Option<Entity<AiPanel>>,
    /// Text elements whose bounds need precise (re)measurement, done during
    /// the next render where a `&Window` is available.
    pending_measure: Vec<ElementId>,
    /// Cached hover state (updated on mouse move) used to pick a cursor that
    /// hints the available action: move over an element, resize over a handle.
    hover_over_element: bool,
    hover_handle: Option<crate::render::Handle>,
    /// Hovered vertex/midpoint control handle of a single selected
    /// line/arrow (wins over `hover_handle` where they overlap).
    hover_point: Option<PointTarget>,
    /// True while a temporary pen stroke is in progress (Shift + left-drag from
    /// any non-Pen tool). The current tool is left untouched, so releasing the
    /// mouse returns to it — Excalidraw's "hold a modifier to sketch" gesture.
    temp_pen: bool,
    /// Ink "笔锋" effect (crate::ink): per-point width from simulated
    /// pressure (slow = thick, fast = thin). On by default so new strokes get
    /// the handwriting feel; off yields the legacy uniform-width stroke.
    /// Applies to new strokes only — existing strokes keep their baked widths.
    pen_taper: bool,
    /// True while a temporary canvas pan is in progress (Ctrl + left-drag from
    /// any tool). Like temp_pen, the active tool is left untouched so releasing
    /// the mouse returns to it.
    temp_pan: bool,
    /// Last-known keyboard modifier state, updated on every mouse move so the
    /// render-time cursor can hint the pending gesture (Ctrl => pan hand,
    /// Shift => pen crosshair) before the button is pressed.
    modifiers: Modifiers,
    /// Open right-click context menu (layer ops / delete / delete-vertex).
    /// None when closed.
    context_menu: Option<ContextMenuState>,
    /// The kit menu drawn for an open `context_menu`, from
    /// `open_context_menu` until the menu dismisses itself.
    context_menu_view: Option<Entity<PopupMenu>>,
    /// Whether the dot grid is painted behind the canvas. Toggled from the
    /// zoom-bar; persisted in the scene file.
    show_grid: bool,
    /// Canvas background color (0xRRGGBB) — the "board surface". None = the
    /// default white board. Switchable from the zoom-bar swatches and by the
    /// AI (`set_canvas_background`); persisted in the scene file.
    canvas_background: Option<u32>,
    /// Slide-presentation mode: Some(page index) while presenting. The camera
    /// fits exactly to that page's rect, all floating chrome hides, and
    /// PageUp/PageDown/Escape flip or exit. None = normal editing view.
    presenting: Option<usize>,
    /// Floating page controls over the running show: visible while the
    /// pointer is active, hidden again after a short idle so the slide owns
    /// the screen.
    present_chrome_visible: bool,
    present_last_move: Option<std::time::Instant>,
    /// Paper-grain material over the canvas (渲染为噪点贴图平铺).
    canvas_texture: Option<PaperTexture>,
    /// Zoom-bar texture picker popup is open (直接点选，不做循环切换).
    texture_picker_open: bool,
    /// Precomputed 256×256 BGRA noise tiles, one per material.
    paper_tiles: [Arc<RenderImage>; 3],
    /// Embedded-image asset store (图片字节 + 解码缓存).
    assets: crate::assets::AssetStore,
    /// Page index to bring the camera to on the next render frame. Set when
    /// the AI **switches pages**: an op landing on a different page than the
    /// AI's previous one moves the camera there (watching each slide being
    /// composed in turn), while same-page ops never steal the camera — the
    /// user can flip to earlier pages and browse while the AI keeps filling
    /// the current one. Consumed by render, outside any update stack
    /// (reading the panel's width inside AiPanel's update panics).
    pending_page_focus: Option<usize>,
    /// The user clicked 适配 and has not panned or zoomed since. While so,
    /// every change of the visible area — a side panel opening or closing,
    /// the window resizing — fits the board's content into it again; manual
    /// navigation drops it instead of yanking the user back.
    auto_fit: bool,
    /// The visible rect (x, y, w, h) that the last content fit was made for.
    auto_fit_rect: Option<(f32, f32, f32, f32)>,
    /// The page the AI last operated on — the stickiness reference for the
    /// follow rule above. Manual page flips don't touch it.
    ai_focus_page: Option<usize>,
    /// In-flight camera glide between pages (flip / present-open). Driven by
    /// a 16ms tick task; render interpolates from `started` with smoothstep.
    page_anim: Option<PageAnim>,
    /// Fade-through-black transition: veil opacity is derived from `started`
    /// in render (in / hold / out), and the camera cuts at hold start.
    fade_veil: Option<FadeVeil>,
    /// Viewport size the presenting camera was last fit to. The fullscreen
    /// toggle and window resizes land a frame after the fit, so render
    /// re-fits whenever the viewport size drifts from this.
    last_present_fit: Option<(f64, f64)>,
    /// True from PresentStart until the first settled fit. During this veil
    /// the presenting view paints solid black — the fullscreen toggle lands
    /// in stages (frameless first, then monitor-sized), and fitting into
    /// those intermediate frames makes the slide visibly chase the window.
    present_debut: bool,
    /// Viewport size last seen while presenting, and when it changed — the
    /// settle detector (a resize counts as settled after a quiet period).
    last_seen_viewport: Option<(f64, f64)>,
    present_resize_at: Option<std::time::Instant>,
    /// Page-follow state: camera + viewport size of the last page fit
    /// (flip / exit show / AI page focus). While the user leaves the camera
    /// untouched, a window resize re-fits the current page automatically;
    /// any manual pan/zoom drops the follow.
    page_fit: Option<(Camera, (f64, f64))>,
    /// The in-app menu bar (Windows/Linux). gpui-kit's `AppMenuBar` renders the
    /// menus registered in `gpui_component::GlobalState` (see
    /// [`app_menus`] + main.rs) and handles its own dropdown open/close,
    /// hover-to-switch, Esc, and key-hint badges, so no open-index state lives
    /// here. Never rendered on macOS, which has the native `set_menus` bar.
    app_menu_bar: Entity<AppMenuBar>,
    /// Independent settings page (shown as a full-area overlay below the
    /// menu bar while `settings_open`). Owned eagerly so its input state
    /// survives open/close cycles; fields re-sync from disk on every open.
    settings_page: Entity<SettingsPage>,
    /// Whether the settings page overlay is currently shown.
    settings_open: bool,
    /// The active workspace: the directory tree holding the user's boards.
    /// Session storage routes into `<root>/.boundless/`.
    workspace: Workspace,
    /// Left explorer panel showing the workspace tree (folders + boards).
    explorer_open: bool,
    /// Explorer tree, re-scanned on open and after create/workspace switches.
    explorer_nodes: Vec<workspace::Node>,
    /// Workspace-relative paths of folders the user expanded. Root-level
    /// folders start expanded on first open.
    explorer_expanded: HashSet<String>,
    /// False until the first explorer open seeded the expanded set above.
    explorer_seeded: bool,
    /// Inline rename state (the row being renamed), None when idle.
    renaming: Option<ExplorerRename>,
    /// Shared single-line input used by the inline rename editor.
    explorer_rename_input: Entity<InputState>,
    /// Workspace-relative path of the explorer row under the pointer; the
    /// ＋/✎ action buttons show only on the hovered row.
    explorer_hover: Option<String>,
    /// The explorer's rows, as the kit tree that draws them. Rebuilt from the
    /// scan, the conversations and `explorer_expanded` whenever any of those
    /// change; `explorer_tree_sig` is the hash of what it was last built
    /// from.
    explorer_tree: Entity<TreeState>,
    explorer_tree_sig: u64,
    /// The toolbar's 「更多」 popover is showing. It exists only while the bar
    /// has buttons that do not fit (see `render_toolbar`).
    toolbar_more_open: bool,
    /// Window content size (w, h) when the camera last agreed with the
    /// viewport; a later change pans the camera half of it, so whatever was
    /// centred stays centred — the rule the side panels' open/close follows.
    viewport_seen: Option<(f32, f32)>,
    /// Sessions grouped by workspace-relative board path, refreshed together
    /// with the tree. The explorer renders them as an expandable level under
    /// each board.
    explorer_sessions: HashMap<String, Vec<SessionMeta>>,
    /// Conversation display mode for newly opened chat UIs: true = compact
    /// bottom bar (the default; watch the agent on the canvas), false =
    /// docked chat panel. Mirrored from/to the live panel on mode switches.
    chat_compact: bool,
    /// AI 面板实时宽度的缓存（紧凑条 = 0.0，面板关闭 = DEFAULT_WIDTH）。
    /// 不直接 read 面板实体：画布 op 会在 AiPanel.update 的嵌套里走到
    /// viewport_bounds（流式任务 → handle_event → board.update →
    /// apply_canvas_op），届时再 read 面板就是重入租约 panic。宽度只在
    /// 打开 / 拖拽缩放 / 紧凑切换 / 关闭四处变化，全部同步到这里——与
    /// set_chat_compact 接收 width 参数是同一思路。
    ai_panel_width_px: f32,
    /// Auto-update flow state (check / download / ready-to-restart). Driven by
    /// the `CheckForUpdates` action + a delayed startup poll; see `src/updater.rs`.
    update_state: crate::updater::UpdateState,
    /// Per-element world-geometry cache (render/cache.rs): skips roughr
    /// generation and spline/ribbon rebuilds for unchanged elements. Pan/zoom
    /// never invalidates it; invalidation is by element fingerprint.
    render_cache: crate::render::cache::RenderCache,
    /// Shaped-text cache: skips per-frame text shaping (wrapped paragraphs
    /// shape per character). Keyed by shaping fingerprint incl. zoom.
    text_cache: crate::render::cache::TextCache,
    /// Per-canvas texture cache (位图画布像素缓冲 → GPU 纹理)，with stale
    /// tracking so the paint phase can free replaced atlas textures.
    canvas_cache: crate::render::raster::CanvasCache,
    /// Per-element raster watercolor images (the 彩 fill), keyed by element
    /// and resolution bucket, with the same stale tracking as the canvases.
    wash_cache: WashCache,
    /// Pixel brush for the next stroke drawn into a raster canvas element
    /// (水彩/钢笔/飞白). Freedraw strokes keep using `style.brush`.
    canvas_brush: CanvasBrush,
}

impl BoardView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);
        // Windows Ink: subclass the window to observe WM_POINTER packets so
        // the ink pipeline gets real stylus pressure and the eraser tip.
        // Idempotent; no-op on other platforms.
        crate::platform::init_pen_input(window);
        let weak_board = cx.weak_entity();
        let settings_page = cx.new(|cx| SettingsPage::new(weak_board, window, cx));
        // Resolve the workspace before anything reads sessions: the AI panel
        // (created later, lazily) lists conversations from the workspace data
        // dir. The last-worked-on board is reopened right after construction.
        let workspace = Workspace::load();
        let _ = workspace.activate();
        let reopen = workspace.last_board();
        let (chat_open, chat_compact) = workspace.chat_prefs();
        cx.set_global(ActiveBoardHandle(cx.weak_entity()));
        // Inline rename editor for the explorer (created once; the row being
        // renamed renders it in place). Enter commits, blur commits too.
        let explorer_rename_input = cx.new(|cx| InputState::new(window, cx).placeholder("名称"));
        cx.subscribe(&explorer_rename_input, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur)
                && this.renaming.is_some()
            {
                this.commit_renaming(cx);
            }
        })
        .detach();
        // The tree toggles its rows itself when driven from the keyboard;
        // its expansion events keep the board's own set in step, since the
        // rename, the session level and the next rebuild all read that set.
        let explorer_tree = cx.new(|cx| TreeState::new(cx));
        cx.subscribe(&explorer_tree, |this, _, event: &TreeEvent, cx| {
            match event {
                TreeEvent::Expanded(id) => {
                    this.explorer_expanded.insert(id.to_string());
                }
                TreeEvent::Collapsed(id) => {
                    this.explorer_expanded.remove(id.as_ref());
                }
            }
            cx.notify();
        })
        .detach();
        let mut view = Self {
            scene: Scene::new(),
            camera: Camera::default(),
            tool: ActiveTool::Select,
            drag: DragState::Idle,
            selection: Vec::new(),
            style: ElementStyle::default(),
            text_font_size: DEFAULT_FONT_SIZE,
            text_font_family: crate::render::HANDWRITTEN_FONT.to_string(),
            text_align: TextAlign::Left,
            history: History::new(),
            editing: None,
            draft: None,
            canvas_bounds: Bounds::default(),
            file_path: None,
            dirty: false,
            notice: None,
            focus_handle,
            ai_panel: None,
            pending_measure: Vec::new(),
            hover_over_element: false,
            hover_handle: None,
            hover_point: None,
            temp_pen: false,
            pen_taper: true,
            temp_pan: false,
            modifiers: Modifiers::default(),
            context_menu: None,
            context_menu_view: None,
            show_grid: false,
            canvas_background: None,
            presenting: None,
            present_chrome_visible: false,
            present_last_move: None,
            canvas_texture: None,
            texture_picker_open: false,
            paper_tiles: [
                paper_tile(PaperTexture::Grain),
                paper_tile(PaperTexture::Kraft),
                paper_tile(PaperTexture::Chalkboard),
            ],
            assets: crate::assets::AssetStore::new(workspace.data_dir().join("assets")),
            pending_page_focus: None,
            auto_fit: false,
            auto_fit_rect: None,
            ai_focus_page: None,
            page_anim: None,
            fade_veil: None,
            last_present_fit: None,
            present_debut: false,
            last_seen_viewport: None,
            present_resize_at: None,
            page_fit: None,
            app_menu_bar: AppMenuBar::new(cx),
            settings_page,
            settings_open: false,
            workspace,
            explorer_open: false,
            explorer_nodes: Vec::new(),
            explorer_expanded: HashSet::new(),
            explorer_seeded: false,
            renaming: None,
            explorer_rename_input,
            explorer_hover: None,
            explorer_tree,
            explorer_tree_sig: 0,
            toolbar_more_open: false,
            viewport_seen: None,
            explorer_sessions: HashMap::new(),
            chat_compact,
            ai_panel_width_px: crate::ai::panel::DEFAULT_WIDTH,
            update_state: crate::updater::UpdateState::default(),
            render_cache: crate::render::cache::RenderCache::new(),
            text_cache: crate::render::cache::TextCache::new(),
            canvas_cache: crate::render::raster::CanvasCache::new(),
            wash_cache: WashCache::new(),
            canvas_brush: CanvasBrush::Ink,
        };
        // Auto-update: poll silently 30s after launch, then every 4h. Only a
        // real available update surfaces (silent = no "up to date" / transient
        // error banners). Stops when the view is dropped.
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_secs(30))
                .await;
            if this
                .update(cx, |this, cx| this.check_for_updates(cx, true))
                .is_err()
            {
                return;
            }
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(4 * 60 * 60))
                    .await;
                if this
                    .update(cx, |this, cx| this.check_for_updates(cx, true))
                    .is_err()
                {
                    return;
                }
            }
        })
        .detach();
        // Reopen the last-worked-on board. No AI panel exists yet; it binds to
        // the board via active_board_key() when the user opens it.
        if let Some(path) = reopen {
            let _ = view.load_board_file(&path);
        }
        // The conversation is on by default: open it on start (in the user's
        // mode) unless they explicitly closed it last session. This also
        // persists the open state via open_ai_panel.
        if chat_open {
            // The camera was just restored from the board file, framed with
            // the panel in exactly this saved mode — open without panning.
            view.open_ai_panel(false, window, cx);
        }
        // Toasts start out clear of the toolbar (and of the panel just opened).
        view.sync_toast_margins(cx);
        // Autosave ticker: while a board with a workspace file is dirty,
        // write it out every 1.5s (the file is always writeable — no dialog
        // path). Detached; the update fails and the loop exits when the
        // window closes.
        let autosave = cx.spawn(async move |this, cx| loop {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(1500))
                .await;
            if this.update(cx, |this, cx| this.autosave_tick(cx)).is_err() {
                return;
            }
        });
        autosave.detach();
        view
    }

    // ------------------------------------------------------------------
    // coordinate helpers

    fn canvas_origin(&self) -> Point<Pixels> {
        self.canvas_bounds.origin
    }

    fn to_world(&self, screen: Point<Pixels>) -> WPoint {
        self.camera.screen_to_world(screen, self.canvas_origin())
    }

    fn hit_tolerance(&self) -> f64 {
        4.0 / self.camera.zoom
    }

    /// Start a freehand drag: the rough-jitter seed is generated once (stable
    /// across draft frames), and ink capture begins with the current zoom,
    /// base stroke width, and 笔锋 state. The first pointer sample is pushed
    /// immediately (with its hardware pressure, when a stylus is live) so
    /// taps aren't lost.
    fn begin_freedraw(&self, world: WPoint) -> DragState {
        let hw = self.hw_pressure();
        let mut collector = crate::ink::InkCollector::new(self.camera.zoom, self.pen_taper);
        collector.push_with_pressure(world, hw);
        DragState::Freedraw {
            collector,
            seed: crate::scene::new_seed(),
        }
    }

    /// Topmost raster canvas element whose surface contains `world` — pen
    /// strokes landing there rasterize into it instead of becoming
    /// board-level freedraw elements.
    fn canvas_at(&self, world: WPoint) -> Option<ElementId> {
        self.scene
            .elements
            .iter()
            .rev()
            .find(|e| matches!(e.kind, ElementKind::Canvas { .. }) && e.bounds.contains(world))
            .map(|e| e.id)
    }

    /// Start a stroke into a raster canvas. Capture mirrors freedraw; the
    /// style is snapshotted here so later board-style changes never affect
    /// the in-progress stroke.
    fn begin_canvas_draw(&self, element_id: ElementId, world: WPoint) -> DragState {
        let hw = self.hw_pressure();
        let mut collector = crate::ink::InkCollector::new(self.camera.zoom, self.pen_taper);
        collector.push_with_pressure(world, hw);
        DragState::CanvasDraw {
            element_id,
            collector,
            style: CanvasStrokeStyle {
                color: self.style.stroke,
                width: self.style.stroke_width,
                opacity: self.style.opacity,
                brush: self.canvas_brush,
            },
        }
    }

    /// Style snapshot for strokes drawn into a raster canvas (board style
    /// at pen-down; later style changes never affect an in-progress stroke).
    fn canvas_style_snapshot(&self) -> CanvasStrokeStyle {
        CanvasStrokeStyle {
            color: self.style.stroke,
            width: self.style.stroke_width,
            opacity: self.style.opacity,
            brush: self.canvas_brush,
        }
    }

    /// Snapshot of an in-progress canvas stroke (collector state → stroke
    /// payload relative to the canvas origin) for live rasterized preview.
    fn live_canvas_stroke(
        &self,
        el: &Element,
        collector: &crate::ink::InkCollector,
        style: &CanvasStrokeStyle,
    ) -> CanvasStroke {
        let origin = WPoint::new(el.bounds.x, el.bounds.y);
        CanvasStroke {
            points: collector.points().iter().map(|p| *p - origin).collect(),
            widths: collector.widths().to_vec(),
            color: style.color,
            width: style.width,
            brush: style.brush,
            opacity: style.opacity,
        }
    }

    /// Freshest stylus pressure for the ink collector (`None` = velocity
    /// simulation). The eraser tip never contributes pressure — it routes to
    /// the eraser instead.
    fn hw_pressure(&self) -> Option<f64> {
        crate::platform::latest_pen_sample()
            .filter(|s| !s.eraser)
            .map(|s| s.pressure as f64)
    }

    // ------------------------------------------------------------------
    // mutations

    fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    fn set_notice(&mut self, msg: impl Into<String>, cx: &mut Context<Self>) {
        self.notice = Some(msg.into());
        cx.notify();
    }

    pub fn set_tool(&mut self, tool: ActiveTool, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_editing(window, cx);
        self.drag = DragState::Idle;
        self.draft = None;
        self.tool = tool;
        if tool != ActiveTool::Select {
            self.selection.clear();
        }
        cx.notify();
    }

    /// Remove an element; bound labels of a removed container go with it.
    fn remove_element(&mut self, id: ElementId) {
        self.scene.remove(id);
        let labels: Vec<ElementId> = self
            .scene
            .elements
            .iter()
            .filter_map(|e| match &e.kind {
                ElementKind::Text {
                    container_id: Some(cid),
                    ..
                } if *cid == id => Some(e.id),
                _ => None,
            })
            .collect();
        for lid in labels {
            self.scene.remove(lid);
        }
    }

    fn delete_selection(&mut self, cx: &mut Context<Self>) {
        if self.selection.is_empty() {
            return;
        }
        self.history.record(&self.scene);
        let ids: Vec<ElementId> = self.selection.drain(..).collect();
        for id in ids {
            self.remove_element(id);
        }
        self.mark_dirty();
        cx.notify();
    }

    /// Delete one vertex of the single selected line/arrow (keeping >= 2
    /// points), re-placing any bound label. Used by the context menu's
    /// "delete vertex" item.
    fn delete_vertex(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(id) = self.selection.first().copied() else {
            return;
        };
        let can = self
            .scene
            .get(id)
            .map(|el| el.is_point_based() && el.absolute_points().len() > 2)
            .unwrap_or(false);
        if !can {
            return;
        }
        self.history.record(&self.scene);
        if let Some(el) = self.scene.get_mut(id) {
            el.remove_point(index);
        }
        self.update_container_labels(&[id]);
        self.context_menu = None;
        self.mark_dirty();
        cx.notify();
    }

    /// Reorder the selected elements in the z-stack. No-op (and no history
    /// entry) when the selection is empty or the move can't apply.
    fn reorder_layers(&mut self, op: LayerOp, cx: &mut Context<Self>) {
        if self.selection.is_empty() {
            return;
        }
        let ids = self.selection.clone();
        let can = match op {
            LayerOp::ToFront => self.scene.can_front(&ids),
            LayerOp::ToBack => self.scene.can_back(&ids),
            LayerOp::Forward => self.scene.can_forward(&ids),
            LayerOp::Backward => self.scene.can_backward(&ids),
        };
        if !can {
            return;
        }
        self.history.record(&self.scene);
        match op {
            LayerOp::ToFront => self.scene.move_to_front(&ids),
            LayerOp::ToBack => self.scene.send_to_back(&ids),
            LayerOp::Forward => self.scene.bring_forward(&ids),
            LayerOp::Backward => self.scene.send_backward(&ids),
        }
        self.context_menu = None;
        self.mark_dirty();
        cx.notify();
    }

    fn undo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_editing(window, cx);
        if self.history.undo(&mut self.scene) {
            self.selection.retain(|id| self.scene.get(*id).is_some());
            cx.notify();
        }
    }

    fn redo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_editing(window, cx);
        if self.history.redo(&mut self.scene) {
            self.selection.retain(|id| self.scene.get(*id).is_some());
            cx.notify();
        }
    }

    fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The settings page absorbs Esc: close it instead of any canvas cancel.
        if self.settings_open {
            self.settings_open = false;
            cx.notify();
            return;
        }
        // An open context menu absorbs Esc: close it instead of clearing the
        // selection / committing an edit. The menu takes Esc itself while it
        // has the focus and hands the focus back; one closed this way does
        // not, so the board takes the focus here.
        if self.context_menu.is_some() {
            self.context_menu = None;
            self.context_menu_view = None;
            self.focus_handle.focus(window, cx);
            cx.notify();
            return;
        }
        // The toolbar's 「更多」 popover absorbs Esc the same way.
        if self.toolbar_more_open {
            self.toolbar_more_open = false;
            cx.notify();
            return;
        }
        if self.editing.is_some() {
            // Esc commits the edit; switch to Select and select a freshly
            // created text element so it can be moved/styled immediately.
            // A bound label selects its container instead.
            if let Some(new_id) = self.commit_editing(window, cx) {
                self.tool = ActiveTool::Select;
                let target = self
                    .scene
                    .get(new_id)
                    .and_then(|e| e.container_id())
                    .unwrap_or(new_id);
                self.selection = vec![target];
                cx.notify();
            }
            return;
        }
        // Nothing in-app left to cancel. Fall through to the system behaviour
        // that GPUI's key dispatch otherwise swallows: macOS exits fullscreen
        // (or un-zooms a maximized window) via the window's default
        // `cancelOperation:`, but GPUI overrides `doCommandBySelector:` without
        // forwarding it up the responder chain, and this `escape` binding
        // consumes the event. Restore that cascade here so Esc can leave the
        // fullscreen/zoomed state the green button put us in.
        let had_state = !matches!(self.drag, DragState::Idle)
            || self.draft.is_some()
            || !self.selection.is_empty();
        self.drag = DragState::Idle;
        self.draft = None;
        self.selection.clear();

        if had_state {
            cx.notify();
        } else if window.is_fullscreen() {
            window.toggle_fullscreen();
        } else if window.is_maximized() {
            window.zoom_window();
        }
    }

    // ------------------------------------------------------------------
    // text editing

    fn start_editing(&mut self, element_id: ElementId, is_new: bool, cx: &mut Context<Self>) {
        let Some(el) = self.scene.get(element_id) else {
            return;
        };
        let (text, font_size, font_family, wrap_width, min_height, container_id, text_align) =
            match &el.kind {
                ElementKind::Text {
                    text,
                    font_size,
                    font_family,
                    wrap_width,
                    min_height,
                    container_id,
                    text_align,
                    ..
                } => (
                    text.clone(),
                    *font_size,
                    font_family.clone(),
                    *wrap_width,
                    *min_height,
                    *container_id,
                    *text_align,
                ),
                _ => return,
            };
        self.editing = Some(EditingState {
            element_id,
            session: TextEditSession::new(&text),
            font_size,
            font_family,
            wrap_width,
            min_height,
            container_id,
            text_align,
            is_new,
        });
        cx.notify();
    }

    /// Double-click on a shape (or text-tool click on one): edit the shape's
    /// bound text label, creating and centering one on first use
    /// (Excalidraw-style labeled shapes).
    fn edit_container_label(&mut self, container_id: ElementId, cx: &mut Context<Self>) {
        // Edit the existing label if the shape already has one.
        let existing = self.scene.elements.iter().find_map(|e| match &e.kind {
            ElementKind::Text {
                container_id: Some(cid),
                ..
            } if *cid == container_id => Some(e.id),
            _ => None,
        });
        if let Some(id) = existing {
            self.selection = vec![id];
            self.start_editing(id, false, cx);
            return;
        }
        let Some(cb) = self.scene.get(container_id).map(|c| c.bounds) else {
            return;
        };
        let mut el = self.new_text_element(WPoint::new(cb.x, cb.y), String::new());
        if let ElementKind::Text {
            wrap_width,
            container_id: cid,
            text_align,
            ..
        } = &mut el.kind
        {
            *wrap_width = Some(cb.w.max(10.0));
            *cid = Some(container_id);
            // Labels are centered on their container by default.
            *text_align = TextAlign::Center;
        }
        place_label(&mut el.bounds, cb, TextAlign::Center);
        self.history.record(&self.scene);
        let id = self.scene.add(el);
        self.pending_measure.push(id);
        self.mark_dirty();
        self.selection = vec![id];
        self.start_editing(id, true, cx);
    }

    /// Commit the in-progress text edit. Returns the id of the element if it
    /// was a newly-created text element with non-empty content — callers use
    /// this to switch to the Select tool and select it (Excalidraw behavior).
    fn commit_editing(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<ElementId> {
        let ed = self.editing.take()?;
        let text = ed.session.text();
        let is_empty = text.trim().is_empty();
        let id = ed.element_id;
        if is_empty {
            // Empty text: remove the element. For a brand-new element the
            // creation was already recorded, so nothing else is needed.
            if !ed.is_new {
                self.history.record(&self.scene);
            }
            self.scene.remove(id);
        } else if let Some(el) = self.scene.get(id) {
            let changed = el.text() != Some(text.as_str());
            if changed {
                if !ed.is_new {
                    self.history.record(&self.scene);
                }
                let (mut w, h) = measure_text(
                    &text,
                    ed.font_size,
                    ed.wrap_width,
                    ed.min_height,
                    &ed.font_family,
                    window,
                );
                // Standalone wrapped boxes keep their wrap width (selection
                // frame matches the editing outline); bound labels hug their
                // content width so centering is true centering.
                if ed.container_id.is_none() {
                    if let Some(ww) = ed.wrap_width {
                        w = ww.max(w);
                    }
                }
                let cb = ed
                    .container_id
                    .and_then(|cid| self.scene.get(cid))
                    .map(|c| c.bounds);
                if let Some(el) = self.scene.get_mut(id) {
                    if let ElementKind::Text { text: t, .. } = &mut el.kind {
                        *t = text.clone();
                    }
                    el.bounds.w = w.max(1.0);
                    el.bounds.h = h.max(1.0);
                    // A bound label keeps its alignment on the container.
                    if let Some(cb) = cb {
                        place_label(&mut el.bounds, cb, ed.text_align);
                    }
                }
                self.mark_dirty();
            }
        }
        // A committed bound label must not stay selected on its own — labels
        // aren't independently selectable; select the container instead.
        if let Some(cid) = ed.container_id {
            if self.selection.contains(&id) {
                self.selection.retain(|s| *s != id);
                if self.scene.get(cid).is_some() && !self.selection.contains(&cid) {
                    self.selection.push(cid);
                }
            }
        }
        cx.notify();
        // Signal a freshly created, non-empty text element so the caller can
        // switch to Select and select it.
        if ed.is_new && !is_empty {
            Some(id)
        } else {
            None
        }
    }

    /// Create a text element using the board's current defaults (style,
    /// font size, font family, alignment).
    fn new_text_element(&self, origin: WPoint, text: String) -> Element {
        let mut el = Element::new_text(origin, text, self.style.clone());
        if let ElementKind::Text {
            font_size,
            font_family,
            text_align,
            ..
        } = &mut el.kind
        {
            *font_size = self.text_font_size;
            *font_family = self.text_font_family.clone();
            *text_align = self.text_align;
        }
        el.bounds.h = self.text_font_size * LINE_HEIGHT;
        el
    }

    /// Text elements the style bar currently controls: selected text
    /// elements plus the bound labels of selected containers.
    fn panel_text_ids(&self) -> Vec<ElementId> {
        let mut ids: Vec<ElementId> = Vec::new();
        for id in &self.selection {
            if self.scene.get(*id).is_some_and(|e| e.is_text()) {
                ids.push(*id);
            }
        }
        for el in &self.scene.elements {
            if let Some(cid) = el.container_id() {
                if self.selection.contains(&cid) && !ids.contains(&el.id) {
                    ids.push(el.id);
                }
            }
        }
        ids
    }

    /// Elements the shape-style buttons (stroke width, roughness) act on:
    /// the selection itself — or the containers when only bound labels are
    /// selected, since stroke width / roughness don't affect text.
    fn panel_shape_ids(&self) -> Vec<ElementId> {
        let bound_labels_only = !self.selection.is_empty()
            && self.selection.iter().all(|id| {
                self.scene.get(*id).is_some_and(|e| {
                    e.container_id()
                        .is_some_and(|cid| self.scene.get(cid).is_some())
                })
            });
        if bound_labels_only {
            self.selection
                .iter()
                .filter_map(|id| self.scene.get(*id))
                .filter_map(|e| e.container_id())
                .collect()
        } else {
            self.selection.clone()
        }
    }

    /// Apply a single AI drawing operation: translate the op into an element,
    /// record it to history (so it's undoable), add it to the scene, and — for
    /// text — queue it for precise remeasure during the next render. This is
    /// the main-thread entry point driven by the AI agent's tool calls.
    pub fn apply_canvas_op(
        &mut self,
        op: CanvasOp,
        pre_assigned_id: Option<uuid::Uuid>,
        cx: &mut Context<Self>,
    ) -> CanvasOpOutcome {
        // Merge the op's optional style over the board's current style so that
        // omitted fields inherit "last used wins" — the same behavior as a
        // hand-drawn shape.
        let style = self.style.clone();
        let styled = |s: CanvasStyle| CanvasStyle::merge_into(s, style);
        // Which page this op's content lands on (the follow-camera target).
        // AddPage/DeletePage manage their own focus inside their arms.
        let mut follow = self.page_of_op(&op);

        let outcome: CanvasOpOutcome = match op {
            CanvasOp::Rectangle {
                x,
                y,
                w,
                h,
                style,
                text,
            } => {
                if !(w > 0.0 && h > 0.0) {
                    return Err(CanvasOpError::invalid_args("矩形宽高必须为正数"));
                }
                let Some(id) = pre_assigned_id else {
                    return Err(CanvasOpError::internal("内部错误：缺少元素 ID"));
                };
                self.history.record(&self.scene);
                let el = Element::new_with_id(
                    id,
                    ElementKind::Rectangle,
                    WBounds::new(x, y, w, h),
                    styled(style),
                );
                let added = self.scene.add(el);
                #[cfg(debug_assertions)]
                if let Some(f) = self
                    .scene
                    .get(added)
                    .map(|e| (e.style.background, e.style.fill_style, e.style.opacity))
                {
                    let (f, fs, op) = f;
                    eprintln!(
                        "[op-diag] shape id={} background={:?} fill_style={:?} opacity={}",
                        &added.to_string()[..8],
                        f,
                        fs,
                        op
                    );
                }
                if let Some(t) = text.filter(|t| !t.is_empty()) {
                    self.add_bound_label(added, WBounds::new(x, y, w, h), t);
                }
                Ok(format!("已添加矩形 id={}", &added.to_string()[..8]))
            }
            CanvasOp::Ellipse {
                x,
                y,
                w,
                h,
                style,
                text,
            } => {
                if !(w > 0.0 && h > 0.0) {
                    return Err(CanvasOpError::invalid_args("椭圆宽高必须为正数"));
                }
                let Some(id) = pre_assigned_id else {
                    return Err(CanvasOpError::internal("内部错误：缺少元素 ID"));
                };
                self.history.record(&self.scene);
                let el = Element::new_with_id(
                    id,
                    ElementKind::Ellipse,
                    WBounds::new(x, y, w, h),
                    styled(style),
                );
                let added = self.scene.add(el);
                #[cfg(debug_assertions)]
                if let Some(f) = self
                    .scene
                    .get(added)
                    .map(|e| (e.style.background, e.style.fill_style, e.style.opacity))
                {
                    let (f, fs, op) = f;
                    eprintln!(
                        "[op-diag] shape id={} background={:?} fill_style={:?} opacity={}",
                        &added.to_string()[..8],
                        f,
                        fs,
                        op
                    );
                }
                if let Some(t) = text.filter(|t| !t.is_empty()) {
                    self.add_bound_label(added, WBounds::new(x, y, w, h), t);
                }
                Ok(format!("已添加椭圆 id={}", &added.to_string()[..8]))
            }
            CanvasOp::Polygon {
                points,
                smooth,
                style,
            } => {
                if points.len() < 3 || points.iter().any(|p| !p.x.is_finite() || !p.y.is_finite()) {
                    return Err(CanvasOpError::invalid_args("多边形至少需要三个有限坐标点"));
                }
                let Some(id) = pre_assigned_id else {
                    return Err(CanvasOpError::internal("内部错误：缺少元素 ID"));
                };
                self.history.record(&self.scene);
                // 水墨多边形的历史默认是实心填充；op 显式指定 fill_style
                // 时以 AI 的选择为准。
                let op_fill_specified = style.fill_style.is_some();
                let pts: Vec<WPoint> = points.iter().map(|p| WPoint::new(p.x, p.y)).collect();
                let mut el = Element::from_absolute_points_with_id(
                    id,
                    |points| ElementKind::Polygon { points, smooth },
                    pts,
                    styled(style),
                );
                if !op_fill_specified {
                    el.style.fill_style = crate::scene::FillStyle::Solid;
                }
                let added = self.scene.add(el);
                #[cfg(debug_assertions)]
                if let Some(f) = self
                    .scene
                    .get(added)
                    .map(|e| (e.style.background, e.style.fill_style, e.style.opacity))
                {
                    let (f, fs, op) = f;
                    eprintln!(
                        "[op-diag] shape id={} background={:?} fill_style={:?} opacity={}",
                        &added.to_string()[..8],
                        f,
                        fs,
                        op
                    );
                }
                Ok(format!("已添加多边形 id={}", &added.to_string()[..8]))
            }
            CanvasOp::AddImage { path, x, y, width } => {
                let p = std::path::PathBuf::from(&path);
                let bytes = std::fs::read(&p).map_err(|e| {
                    CanvasOpError::invalid_args(format!("读取图片失败 {}: {e}", p.display()))
                })?;
                let decoded = image::load_from_memory(&bytes)
                    .map_err(|e| CanvasOpError::invalid_args(format!("图片解码失败: {e}")))?;
                let (iw, ih) = (
                    decoded.width().max(1) as f64,
                    decoded.height().max(1) as f64,
                );
                let ext = p
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("png")
                    .to_string();
                let asset = self
                    .assets
                    .store(&bytes, &ext)
                    .map_err(|e| CanvasOpError::internal(format!("写入图片资源失败: {e}")))?;
                let w = width.unwrap_or(320.0).clamp(20.0, 4000.0);
                let h = w * ih / iw;
                let vis = self.visible_world_bounds(cx);
                let x = x.unwrap_or(vis.center().x - w / 2.0);
                let y = y.unwrap_or(vis.center().y - h / 2.0);
                self.history.record(&self.scene);
                let el = Element::new_with_id(
                    pre_assigned_id.unwrap_or_else(uuid::Uuid::new_v4),
                    ElementKind::Image { asset },
                    WBounds::new(x, y, w, h),
                    ElementStyle::default(),
                );
                let added = self.scene.add(el);
                Ok(format!(
                    "已添加图片 id={} 显示 {}×{} 世界单位（原始 {}×{}px），位置 ({:.0},{:.0})",
                    &added.to_string()[..8],
                    w as i64,
                    h as i64,
                    iw as i64,
                    ih as i64,
                    x,
                    y
                ))
            }
            CanvasOp::AddCanvas {
                x,
                y,
                w,
                h,
                background,
                strokes,
            } => {
                let w = w.unwrap_or(480.0).clamp(80.0, 2000.0);
                let h = h.unwrap_or(320.0).clamp(80.0, 2000.0);
                let vis = self.visible_world_bounds(cx);
                let x = x.unwrap_or(vis.center().x - w / 2.0);
                let y = y.unwrap_or(vis.center().y - h / 2.0);
                let origin = WPoint::new(x, y);
                let mut el_strokes = Vec::with_capacity(strokes.len());
                for (si, s) in strokes.iter().enumerate() {
                    if s.points.len() < 2 {
                        return Err(CanvasOpError::invalid_args(format!(
                            "第 {} 笔至少需要 2 个点",
                            si + 1
                        )));
                    }
                    if s.points
                        .iter()
                        .any(|p| !(p.x.is_finite() && p.y.is_finite()))
                    {
                        return Err(CanvasOpError::invalid_args(format!(
                            "第 {} 笔含有非法坐标",
                            si + 1
                        )));
                    }
                    el_strokes.push(CanvasStroke {
                        points: s
                            .points
                            .iter()
                            .map(|p| WPoint::new(p.x - origin.x, p.y - origin.y))
                            .collect(),
                        widths: Vec::new(),
                        color: s.color.unwrap_or(0x1e1e1e),
                        width: s.width.unwrap_or(6.0).clamp(1.0, 40.0),
                        brush: s.brush.unwrap_or(CanvasBrush::Watercolor),
                        opacity: s.opacity.unwrap_or(1.0).clamp(0.05, 1.0),
                    });
                }
                self.history.record(&self.scene);
                let style = ElementStyle {
                    background: Some(background.unwrap_or(0xfffdf6)),
                    ..ElementStyle::default()
                };
                // AI strokes arrive width-uniform: give them ratios and the
                // same pen-up tail taper hand strokes get, so wash bands
                // don't end in visible round capsules.
                for s in &mut el_strokes {
                    if s.widths.is_empty() {
                        s.widths = vec![1.0; s.points.len()];
                    }
                    crate::scene::taper_widths_tail(&mut s.widths);
                }
                let wet_brushes: Vec<CanvasBrush> = el_strokes.iter().map(|s| s.brush).collect();
                let el = Element::new_with_id(
                    pre_assigned_id.unwrap_or_else(uuid::Uuid::new_v4),
                    ElementKind::Canvas {
                        strokes: el_strokes,
                    },
                    WBounds::new(x, y, w, h),
                    style,
                );
                let added = self.scene.add(el);
                // AI 画进来的水彩同样落纸晕开（一批同时开始，整幅一起沉
                // 定下来）。
                self.canvas_cache.seed_wet(added, 0, &wet_brushes);
                Ok(format!(
                    "已添加位图画布 id={} {}×{}，{} 笔水彩/墨迹（落笔自动裁剪在画布内），位置 ({:.0},{:.0})",
                    &added.to_string()[..8],
                    w as i64,
                    h as i64,
                    strokes.len(),
                    x,
                    y
                ))
            }
            CanvasOp::Diamond {
                x,
                y,
                w,
                h,
                style,
                text,
            } => {
                if !(w > 0.0 && h > 0.0) {
                    return Err(CanvasOpError::invalid_args("菱形宽高必须为正数"));
                }
                let Some(id) = pre_assigned_id else {
                    return Err(CanvasOpError::internal("内部错误：缺少元素 ID"));
                };
                self.history.record(&self.scene);
                let el = Element::new_with_id(
                    id,
                    ElementKind::Diamond,
                    WBounds::new(x, y, w, h),
                    styled(style),
                );
                let added = self.scene.add(el);
                #[cfg(debug_assertions)]
                if let Some(f) = self
                    .scene
                    .get(added)
                    .map(|e| (e.style.background, e.style.fill_style, e.style.opacity))
                {
                    let (f, fs, op) = f;
                    eprintln!(
                        "[op-diag] shape id={} background={:?} fill_style={:?} opacity={}",
                        &added.to_string()[..8],
                        f,
                        fs,
                        op
                    );
                }
                if let Some(t) = text.filter(|t| !t.is_empty()) {
                    self.add_bound_label(added, WBounds::new(x, y, w, h), t);
                }
                Ok(format!("已添加菱形 id={}", &added.to_string()[..8]))
            }
            CanvasOp::Line {
                points,
                style,
                text,
            } => {
                let pts: Vec<WPoint> = points.into_iter().map(Into::into).collect();
                if pts.len() < 2 {
                    return Err(CanvasOpError::invalid_args("至少需要两个坐标点"));
                }
                let Some(id) = pre_assigned_id else {
                    return Err(CanvasOpError::internal("内部错误：缺少元素 ID"));
                };
                self.history.record(&self.scene);
                let el = Element::from_absolute_points_with_id(
                    id,
                    |p| ElementKind::Line { points: p },
                    pts,
                    styled(style),
                );
                let bounds = el.bounds;
                let added = self.scene.add(el);
                #[cfg(debug_assertions)]
                if let Some(f) = self
                    .scene
                    .get(added)
                    .map(|e| (e.style.background, e.style.fill_style, e.style.opacity))
                {
                    let (f, fs, op) = f;
                    eprintln!(
                        "[op-diag] shape id={} background={:?} fill_style={:?} opacity={}",
                        &added.to_string()[..8],
                        f,
                        fs,
                        op
                    );
                }
                if let Some(t) = text.filter(|t| !t.is_empty()) {
                    self.add_bound_label(added, bounds, t);
                }
                Ok(format!("已添加直线 id={}", &added.to_string()[..8]))
            }
            CanvasOp::Arrow {
                points,
                start_arrowhead,
                end_arrowhead,
                style,
                text,
            } => {
                let pts: Vec<WPoint> = points.into_iter().map(Into::into).collect();
                if pts.len() < 2 {
                    return Err(CanvasOpError::invalid_args("至少需要两个坐标点"));
                }
                let Some(id) = pre_assigned_id else {
                    return Err(CanvasOpError::internal("内部错误：缺少元素 ID"));
                };
                self.history.record(&self.scene);
                let el = Element::from_absolute_points_with_id(
                    id,
                    |p| ElementKind::Arrow {
                        points: p,
                        start_arrowhead,
                        end_arrowhead,
                    },
                    pts,
                    styled(style),
                );
                let bounds = el.bounds;
                let added = self.scene.add(el);
                #[cfg(debug_assertions)]
                if let Some(f) = self
                    .scene
                    .get(added)
                    .map(|e| (e.style.background, e.style.fill_style, e.style.opacity))
                {
                    let (f, fs, op) = f;
                    eprintln!(
                        "[op-diag] shape id={} background={:?} fill_style={:?} opacity={}",
                        &added.to_string()[..8],
                        f,
                        fs,
                        op
                    );
                }
                if let Some(t) = text.filter(|t| !t.is_empty()) {
                    self.add_bound_label(added, bounds, t);
                }
                Ok(format!("已添加箭头 id={}", &added.to_string()[..8]))
            }
            CanvasOp::Text {
                x,
                y,
                text,
                font_size,
                align,
                font_family,
                wrap_width,
                anchor,
                style,
            } => {
                let Some(id) = pre_assigned_id else {
                    return Err(CanvasOpError::internal("内部错误：缺少元素 ID"));
                };
                let fs = font_size.unwrap_or(self.text_font_size).max(4.0);
                let ta = align.map(Into::into).unwrap_or(self.text_align);
                let anchor = anchor.filter(|a| a == "center");
                let text = crate::ai::canvas_ops::normalize_text(text);
                self.history.record(&self.scene);
                let mut el = Element::new_text(WPoint::new(x, y), text, styled(style));
                // Override the auto-generated id with the pre-assigned one.
                el.id = id;
                if let ElementKind::Text {
                    font_size: fs2,
                    text_align: ta2,
                    font_family: family2,
                    wrap_width: wrap2,
                    anchor: anchor2,
                    ..
                } = &mut el.kind
                {
                    *fs2 = fs;
                    *ta2 = ta;
                    *anchor2 = anchor.clone();
                    // Font alias → concrete family (unknown aliases degrade to
                    // the hand-drawn default instead of tofu).
                    if let Some(family) = font_family {
                        *family2 = crate::render::resolve_font_family(&family);
                    }
                    *wrap2 = wrap_width;
                }
                // Rough estimate; render() refines with the real text system,
                // the same pre-sizing a freshly created text element gets.
                // With wrap_width the estimated width is capped so the
                // pre-measure box approximates the wrapped layout.
                let lines = el.text().map(|t| t.lines().count()).unwrap_or(1).max(1);
                let max_chars = el
                    .text()
                    .map(|t| t.lines().map(|l| l.chars().count()).max().unwrap_or(1))
                    .unwrap_or(1);
                el.bounds.w = (max_chars as f64 * fs)
                    .min(wrap_width.unwrap_or(f64::MAX))
                    .max(1.0);
                el.bounds.h = lines as f64 * fs * LINE_HEIGHT;
                // Center anchor: x is the horizontal center line — shift left
                // by half the estimated width now; the render refinement
                // re-centers with the measured width (see pending_measure).
                if anchor.is_some() {
                    el.bounds.x -= el.bounds.w / 2.0;
                }
                let added = self.scene.add(el);
                #[cfg(debug_assertions)]
                if let Some(f) = self
                    .scene
                    .get(added)
                    .map(|e| (e.style.background, e.style.fill_style, e.style.opacity))
                {
                    let (f, fs, op) = f;
                    eprintln!(
                        "[op-diag] shape id={} background={:?} fill_style={:?} opacity={}",
                        &added.to_string()[..8],
                        f,
                        fs,
                        op
                    );
                }
                self.pending_measure.push(added);
                Ok(format!("已添加文本 id={}", &added.to_string()[..8]))
            }
            CanvasOp::SetTexture { texture } => {
                let label = match texture {
                    Some(Some(t)) => {
                        self.set_canvas_texture(Some(t), cx);
                        let name = match t {
                            crate::scene::PaperTexture::Grain => "水彩纸",
                            crate::scene::PaperTexture::Kraft => "牛皮纸",
                            crate::scene::PaperTexture::Chalkboard => "黑板",
                        };
                        format!("画布材质：{name}")
                    }
                    Some(None) => {
                        self.set_canvas_texture(None, cx);
                        "画布材质已移除".to_string()
                    }
                    None => "未指定画布材质".to_string(),
                };
                Ok(label)
            }
            CanvasOp::SetBackground { color } => {
                let label = match color {
                    Some(c) => {
                        self.set_canvas_background(Some(c), cx);
                        format!("画布底色已设为 #{:06x}", c)
                    }
                    None => {
                        self.set_canvas_background(None, cx);
                        "画布底色已恢复白色".to_string()
                    }
                };
                Ok(label)
            }
            CanvasOp::Mindmap { root, cx, cy } => {
                let Some(root_id) = pre_assigned_id else {
                    return Err(CanvasOpError::internal("内部错误：缺少元素 ID"));
                };
                let input = crate::scene::mindmap::MindmapNodeInput::from(&root);
                let center = WPoint::new(cx.unwrap_or(800.0), cy.unwrap_or(500.0));
                let layout = crate::scene::mindmap::layout(&input, center);
                let node_count = layout.nodes.len();
                self.history.record(&self.scene);
                // Links first so node boxes (and labels) paint on top of them.
                // Roughness 0.5: curves stay hand-drawn but n curves fanning
                // out of one node edge don't fray into a knot.
                for link in &layout.links {
                    let mut style = ElementStyle {
                        stroke: link.stroke,
                        stroke_width: 2.0,
                        roughness: 0.5,
                        ..ElementStyle::default()
                    };
                    style.line_type = LineType::Curved;
                    let el = Element::from_absolute_points(
                        |p| ElementKind::Line { points: p },
                        link.points.clone(),
                        style,
                    );
                    self.scene.add(el);
                }
                for (i, spec) in layout.nodes.iter().enumerate() {
                    let mut style = ElementStyle {
                        stroke: spec.stroke,
                        background: Some(spec.fill),
                        stroke_width: match spec.level {
                            0 => 2.5,
                            1 => 2.0,
                            _ => 1.5,
                        },
                        roughness: 1.0,
                        ..ElementStyle::default()
                    };
                    style.fill_style = crate::scene::FillStyle::Solid;
                    let el = if i == 0 {
                        Element::new_with_id(root_id, ElementKind::Rectangle, spec.bounds, style)
                    } else {
                        Element::new(ElementKind::Rectangle, spec.bounds, style)
                    };
                    let added = self.scene.add(el);
                    // Node boxes are sized to the text (+ margin), so the
                    // label folds only on a gross estimate miss.
                    self.add_bound_label_with_wrap(
                        added,
                        spec.bounds,
                        spec.text.clone(),
                        Some(spec.bounds.w + 40.0),
                    );
                }
                Ok(format!(
                    "已添加思维导图（{node_count} 个节点）id={}",
                    &root_id.to_string()[..8]
                ))
            }
            CanvasOp::AddPage {
                title,
                ratio,
                effect,
            } => {
                let r = match ratio.as_deref().map(PageRatio::parse) {
                    Some(Some(r)) => r,
                    Some(None) => {
                        return Err(CanvasOpError::invalid_args(
                            "ratio 只支持 16:9 / 4:3 / 9:16 / 3:4 / 1:1",
                        ));
                    }
                    None => PageRatio::default(),
                };
                let eff = match effect
                    .as_deref()
                    .map(crate::scene::pages::PageEffect::parse)
                {
                    Some(Some(e)) => e,
                    Some(None) => {
                        return Err(CanvasOpError::invalid_args(
                            "effect 只支持 slide / fade / none",
                        ));
                    }
                    None => crate::scene::pages::PageEffect::default(),
                };
                let (rect, title, number) = {
                    let (p, n) =
                        crate::scene::pages::push_page(&mut self.scene.pages, title, r, eff);
                    (p.bounds(), p.title.clone(), n)
                };
                // Follow camera: the AI switched to the new page. Deferred to
                // the next render frame (this op runs inside the AiPanel's
                // update, where reading the panel's width panics).
                follow = Some(number - 1);
                self.mark_dirty();
                cx.notify();
                Ok(format!(
                    "已创建第 {number} 页「{title}」（{}），区域 ({},{}) 尺寸 {}×{}。立即绘制本页的全部内容，画完再开下一页；不要先把所有页面都开完再回头填内容。",
                    r.label(),
                    rect.x as i32,
                    rect.y as i32,
                    rect.w as i32,
                    rect.h as i32
                ))
            }
            CanvasOp::DeletePage { number } => {
                if self.scene.pages.is_empty() {
                    return Err(CanvasOpError::not_found("画布上没有页面"));
                }
                let idx = match number {
                    Some(n) if n >= 1 => {
                        if n > self.scene.pages.len() {
                            return Err(CanvasOpError::not_found(format!(
                                "第 {n} 页不存在（共 {} 页）",
                                self.scene.pages.len()
                            )));
                        }
                        n - 1
                    }
                    _ => self.scene.pages.len() - 1,
                };
                let title = self.scene.pages[idx].title.clone();
                self.scene.pages.remove(idx);
                // Keep the presenting index valid (flip clamps on next use).
                if let Some(p) = self.presenting {
                    self.presenting = Some(if idx < p {
                        p.saturating_sub(1)
                    } else {
                        p.min(self.scene.pages.len().saturating_sub(1))
                    });
                }
                if self.ai_focus_page == Some(idx) {
                    self.ai_focus_page = None;
                }
                self.mark_dirty();
                cx.notify();
                Ok(format!(
                    "已删除第 {} 页「{title}」（页内元素保留在画布上）。剩余 {} 页。",
                    idx + 1,
                    self.scene.pages.len()
                ))
            }
            CanvasOp::UpdateElement {
                id,
                x,
                y,
                mut text,
                style,
                font_size,
            } => {
                // The model only knows the 8-char id prefix draw tools report
                // back, so resolve by prefix (also accepts a full UUID).
                let Some(uuid) = self.scene.find_by_id_prefix(&id) else {
                    return Err(CanvasOpError::not_found(format!("找不到元素 id={id}")));
                };
                text = text.map(|t| crate::ai::canvas_ops::normalize_text(t));
                self.history.record(&self.scene);
                // Phase 1: update position / style / font size (needs a mutable
                // borrow of the element).
                let mut needs_label_update = false;
                let mut remeasure = false;
                if let Some(el) = self.scene.get_mut(uuid) {
                    if let Some(nx) = x {
                        el.bounds.x = nx;
                    }
                    if let Some(ny) = y {
                        el.bounds.y = ny;
                    }
                    // Style override: omitted fields keep the element's current
                    // style (same "last used wins" overlay as a fresh draw).
                    let base = el.style.clone();
                    el.style = style.merge_into(base);
                    // Determine if this is a standalone text element.
                    if let Some(nt) = &text {
                        if let ElementKind::Text {
                            text: ref mut t, ..
                        } = el.kind
                        {
                            *t = nt.clone();
                        } else {
                            needs_label_update = true;
                        }
                    }
                    // font_size applies only to text elements.
                    if let Some(fs) = font_size {
                        if let ElementKind::Text {
                            font_size: ref mut f,
                            ..
                        } = el.kind
                        {
                            *f = fs.max(4.0);
                            remeasure = true;
                        }
                    }
                }
                if remeasure {
                    self.pending_measure.push(uuid);
                }
                // Phase 2: if the element is a shape (not Text), update or
                // create its bound label. Done in a separate scope so the
                // earlier mutable borrow is released.
                if needs_label_update {
                    if let Some(nt) = &text {
                        // Find existing bound label for this container.
                        let label_id = self.scene.elements.iter().find_map(|e| {
                            if let ElementKind::Text {
                                container_id: Some(cid),
                                ..
                            } = &e.kind
                            {
                                if *cid == uuid {
                                    Some(e.id)
                                } else {
                                    None
                                }
                            } else {
                                None
                            }
                        });
                        if let Some(lid) = label_id {
                            if let Some(label) = self.scene.get_mut(lid) {
                                if let ElementKind::Text {
                                    text: ref mut t, ..
                                } = label.kind
                                {
                                    *t = nt.clone();
                                }
                            }
                            let cb = self.scene.get(uuid).map(|e| e.bounds);
                            if let Some(cb) = cb {
                                if let Some(label) = self.scene.get_mut(lid) {
                                    place_label(&mut label.bounds, cb, TextAlign::Center);
                                }
                            }
                            self.pending_measure.push(lid);
                        } else if let Some(cb) = self.scene.get(uuid).map(|e| e.bounds) {
                            self.add_bound_label(uuid, cb, nt.clone());
                        }
                    }
                }
                // Phase 3: move bound labels to follow the (possibly moved) container.
                if x.is_some() || y.is_some() {
                    let cb = self.scene.get(uuid).map(|e| e.bounds);
                    if let Some(cb) = cb {
                        for e in self.scene.elements.iter_mut() {
                            if let ElementKind::Text {
                                container_id: Some(cid),
                                ..
                            } = &e.kind
                            {
                                if *cid == uuid {
                                    place_label(&mut e.bounds, cb, TextAlign::Center);
                                }
                            }
                        }
                    }
                }
                Ok(format!("已更新元素 id={}", &uuid.to_string()[..8]))
            }
            CanvasOp::DeleteElement { id } => {
                let Some(uuid) = self.scene.find_by_id_prefix(&id) else {
                    return Err(CanvasOpError::not_found(format!("找不到元素 id={id}")));
                };
                self.history.record(&self.scene);
                self.remove_element(uuid);
                Ok(format!("已删除元素 id={}", &uuid.to_string()[..8]))
            }
            CanvasOp::SetElementPoints { id, points } => {
                let Some(uuid) = self.scene.find_by_id_prefix(&id) else {
                    return Err(CanvasOpError::not_found(format!("找不到元素 id={id}")));
                };
                if points.len() < 2 || points.iter().any(|p| !p.x.is_finite() || !p.y.is_finite()) {
                    return Err(CanvasOpError::invalid_args("points 需要 ≥ 2 个有限坐标点"));
                }
                let pts: Vec<WPoint> = points.into_iter().map(Into::into).collect();
                let Some(el) = self.scene.elements.iter_mut().find(|e| e.id == uuid) else {
                    return Err(CanvasOpError::not_found(format!("找不到元素 id={id}")));
                };
                if !el.set_absolute_points(pts) {
                    return Err(CanvasOpError::invalid_args(
                        "该元素不支持摆姿势（只有线条/箭头/多边形/自由绘制可以改点）",
                    ));
                }
                self.history.record(&self.scene);
                Ok(format!(
                    "已调整 id={} 的形状（{} 个点）。肢体动作已更新",
                    &uuid.to_string()[..8],
                    self.scene
                        .get(uuid)
                        .map(|e| e.absolute_points().len())
                        .unwrap_or(0)
                ))
            }
            CanvasOp::Clear => {
                self.history.record(&self.scene);
                self.scene.restore(Vec::new());
                self.selection.clear();
                self.editing = None;
                Ok("已清空画布".to_string())
            }
        };
        // Follow camera: when the AI switches to a different page, bring the
        // view along (deferred to render). Same-page ops never move the
        // camera, so the user can browse other pages while the AI keeps
        // filling the one it's on.
        if outcome.is_ok() {
            if let Some(p) = follow {
                if self.ai_focus_page != Some(p) {
                    self.ai_focus_page = Some(p);
                    if self.presenting.is_none() {
                        self.pending_page_focus = Some(p);
                    }
                }
            }
        }
        if outcome.is_ok() {
            self.mark_dirty();
            cx.notify();
        }
        outcome
    }

    /// The page an op's content lands on (its anchor point's containing
    /// page) — the follow-camera target. `None` = not page-bound (background,
    /// clear, page ops) or landing in the gap between pages.
    fn page_of_op(&self, op: &CanvasOp) -> Option<usize> {
        let (x, y) = match op {
            CanvasOp::Rectangle { x, y, w, h, .. }
            | CanvasOp::Ellipse { x, y, w, h, .. }
            | CanvasOp::Diamond { x, y, w, h, .. } => (x + w / 2.0, y + h / 2.0),
            // Text: x is the top-left corner — or the center line when
            // center-anchored; both land inside the target page.
            CanvasOp::Text { x, y, .. } => (*x, *y),
            CanvasOp::Line { points, .. } | CanvasOp::Arrow { points, .. } => {
                let p = points.get(points.len() / 2)?;
                (p.x, p.y)
            }
            CanvasOp::Polygon { points, .. } => {
                let p = points.first()?;
                (p.x, p.y)
            }
            CanvasOp::Mindmap { cx, cy, .. } => (cx.unwrap_or(800.0), cy.unwrap_or(500.0)),
            CanvasOp::UpdateElement { id, x, y, .. } => {
                let uuid = self.scene.find_by_id_prefix(id)?;
                let el = self.scene.get(uuid)?;
                match (x, y) {
                    (Some(nx), Some(ny)) => (*nx, *ny),
                    _ => (
                        el.bounds.x + el.bounds.w / 2.0,
                        el.bounds.y + el.bounds.h / 2.0,
                    ),
                }
            }
            _ => return None,
        };
        crate::scene::pages::page_at(&self.scene.pages, x, y)
    }

    /// Create a bound text label centered inside a container shape. Mirrors
    /// what `edit_container_label` does for interactive double-click: creates a
    /// `Text` element with `container_id` set, wraps to the container width,
    /// centers it, and queues it for measurement so the real text system
    /// refines its bounds on the next render.
    ///
    /// For line/arrow containers, a white background is added to the label so
    /// the text is readable over the line stroke.
    fn add_bound_label(&mut self, container_id: ElementId, bounds: WBounds, text: String) {
        self.add_bound_label_with_wrap(container_id, bounds, text, None);
    }

    /// Like [`add_bound_label`] with an explicit wrap width. `None` wraps
    /// 6px inside the container's border — right for fixed-size shapes
    /// (flowchart nodes). Shapes whose box is SIZED to the text (mind map
    /// nodes) pass a wide gate instead: the box already carries the safety
    /// margin, so a 1px underestimate folding the last character onto a
    /// spilling second line is pure harm (实测：「分析型 OLAP 引擎」).
    fn add_bound_label_with_wrap(
        &mut self,
        container_id: ElementId,
        bounds: WBounds,
        text: String,
        wrap_override: Option<f64>,
    ) {
        // Check if the container is a line/arrow — those need a label background
        // so text is legible over the stroke.
        let is_line_container = self.scene.get(container_id).is_some_and(|e| {
            matches!(e.kind, ElementKind::Arrow { .. } | ElementKind::Line { .. })
        });
        let mut el = self.new_text_element(WPoint::new(bounds.x, bounds.y), text);
        if let ElementKind::Text {
            wrap_width,
            container_id: cid,
            text_align,
            ..
        } = &mut el.kind
        {
            *wrap_width = Some(wrap_override.unwrap_or_else(|| (bounds.w - 12.0).max(10.0)));
            *cid = Some(container_id);
            *text_align = TextAlign::Center;
        }
        // Give line/arrow labels an opaque white background so the label text
        // is readable on top of the line stroke.
        if is_line_container {
            el.style.background = Some(0xffffff);
        }
        place_label(&mut el.bounds, bounds, TextAlign::Center);
        let id = self.scene.add(el);
        self.pending_measure.push(id);
    }

    /// 模板库目录：`<workspace>/.boundless/templates`。AI 模板工具
    /// （save/stamp/list_template）按名字存取可复用的角色/场景/道具模板。
    pub fn templates_dir(&self) -> PathBuf {
        self.workspace.data_dir().join("templates")
    }

    /// AI 模板工具：按 id 前缀提取元素（深拷贝，含其容器绑定标签），供
    /// `save_template` 持久化为模板。前缀全部解析失败或一个元素都没选中时
    /// 返回 NotFound。
    pub fn extract_elements(&self, prefixes: &[String]) -> Result<Vec<Element>, CanvasOpError> {
        let mut picked_ids: Vec<ElementId> = Vec::new();
        let mut picked: Vec<Element> = Vec::new();
        for p in prefixes {
            let uuid = self
                .scene
                .find_by_id_prefix(p)
                .ok_or_else(|| CanvasOpError::not_found(format!("找不到元素 id={p}")))?;
            if picked_ids.contains(&uuid) {
                continue;
            }
            if let Some(el) = self.scene.get(uuid) {
                picked_ids.push(uuid);
                picked.push(el.clone());
            }
        }
        // 容器的绑定标签跟随入库（标签在 scene 里的位置可能在容器之前）。
        let labels: Vec<Element> = self
            .scene
            .elements
            .iter()
            .filter(|el| {
                matches!(el.kind,
                    ElementKind::Text { container_id: Some(cid), .. } if picked_ids.contains(&cid))
            })
            .cloned()
            .collect();
        picked.extend(labels);
        if picked.is_empty() {
            return Err(CanvasOpError::not_found("没有可提取的元素"));
        }
        Ok(picked)
    }

    /// [`Self::extract_elements`] 的"提取并删除"变体：`save_template` 传
    /// delete_source=true 时，元素收进模板库后画布上不再保留原图（一次历史
    /// 记录，可整体撤销）。
    pub fn extract_and_delete_elements(
        &mut self,
        prefixes: &[String],
        cx: &mut Context<Self>,
    ) -> Result<Vec<Element>, CanvasOpError> {
        let picked = self.extract_elements(prefixes)?;
        self.history.record(&self.scene);
        for el in &picked {
            self.scene.remove(el.id);
        }
        self.mark_dirty();
        cx.notify();
        Ok(picked)
    }

    /// AI 模板工具：把一批预变换好的元素（模板盖章产物 / 对话气泡组合）
    /// 整体插入画布。一次历史记录（整体可撤销）；文字元素排队精确测量；
    /// 若落点在某张幻灯片页面内，相机跟随该页。返回短 id 列表。
    pub fn insert_elements(
        &mut self,
        elements: Vec<Element>,
        cx: &mut Context<Self>,
    ) -> CanvasOpOutcome {
        if elements.is_empty() {
            return Err(CanvasOpError::invalid_args("没有可插入的元素"));
        }
        // 碰撞提示在插入前算：与既有"同类体量"元素的半掩埋叠放通常是事故
        // （窗穿头/道具压脸），把警告附在结果里让模型自行判断处置。
        let hints = crate::scene::templates::overlap_warnings(&self.scene.elements, &elements);
        self.history.record(&self.scene);
        let mut short_ids: Vec<String> = Vec::with_capacity(elements.len());
        let mut bbox: Option<WBounds> = None;
        for el in elements {
            if el.is_text() {
                self.pending_measure.push(el.id);
            }
            bbox = Some(match bbox {
                Some(u) => u.union(&el.bounds),
                None => el.bounds,
            });
            let id = self.scene.add(el);
            short_ids.push(id.to_string()[..8].to_string());
        }
        // 页面跟随：与 apply_canvas_op 的 follow 语义一致。
        if let Some(b) = bbox {
            let page = crate::scene::pages::page_at(&self.scene.pages, b.center().x, b.center().y);
            if let Some(p) = page {
                if self.ai_focus_page != Some(p) {
                    self.ai_focus_page = Some(p);
                    if self.presenting.is_none() {
                        self.pending_page_focus = Some(p);
                    }
                }
            }
        }
        self.mark_dirty();
        cx.notify();
        let mut message = format!(
            "已插入 {} 个元素，id 依次为：{}",
            short_ids.len(),
            short_ids.join(", ")
        );
        if !hints.is_empty() {
            message.push_str("。⚠️ 碰撞提示：");
            message.push_str(&hints.join("；"));
        }
        Ok(message)
    }

    /// Build a lightweight snapshot of all canvas elements for the AI agent's
    /// `list_elements` tool. Each entry carries the element's short id, kind
    /// label, optional text, and bounding box.
    pub fn element_snapshot(&self) -> Vec<crate::ai::tools::ElementSnapshot> {
        use crate::ai::tools::ElementSnapshot;
        self.scene
            .elements
            .iter()
            .map(|el| {
                let (kind, text) = match &el.kind {
                    ElementKind::Rectangle => ("rectangle", el.text().map(|t| t.to_string())),
                    ElementKind::Ellipse => ("ellipse", el.text().map(|t| t.to_string())),
                    ElementKind::Diamond => ("diamond", el.text().map(|t| t.to_string())),
                    ElementKind::Arrow { .. } => ("arrow", el.text().map(|t| t.to_string())),
                    ElementKind::Line { .. } => ("line", el.text().map(|t| t.to_string())),
                    ElementKind::Text { text, .. } => ("text", Some(text.clone())),
                    ElementKind::Freedraw { .. } => ("freedraw", None),
                    ElementKind::Polygon { .. } => ("polygon", None),
                    ElementKind::Image { asset } => ("image", Some(asset.clone())),
                    ElementKind::Canvas { strokes } => {
                        ("canvas", Some(format!("{} 笔", strokes.len())))
                    }
                };
                ElementSnapshot {
                    id: el.id.to_string()[..8].to_string(),
                    kind: kind.to_string(),
                    text,
                    x: el.bounds.x,
                    y: el.bounds.y,
                    w: el.bounds.w,
                    h: el.bounds.h,
                }
            })
            .collect()
    }

    /// Build the per-turn runtime-context snapshot the AI agent sees before it
    /// draws: the visible world region, the current canvas contents, and the
    /// style that omitted `style` fields inherit. Mirrors the harness pattern
    /// of injecting dynamic state as a fresh snapshot each turn (so the model
    /// never acts on stale state) instead of baking it into the static system
    /// prompt. The "supersedes earlier snapshots" header is added by the agent.
    pub fn runtime_context(&self) -> String {
        let mut body = String::new();

        // The agent's clock: models have no idea what day it is, and decks /
        // posters routinely carry dates. Fresh every turn — a long session
        // crossing midnight stays correct without any tool call.
        body.push_str(&now_line());
        body.push('\n');

        // Visible world region so the agent draws on-screen instead of at the
        // hardcoded [0,1600]x[0,1000] the system prompt uses as a fallback.
        let origin = self.canvas_origin();
        if self.canvas_bounds.size.width.to_f64() > 0.0
            && self.canvas_bounds.size.height.to_f64() > 0.0
        {
            let br_screen = point(
                origin.x + self.canvas_bounds.size.width,
                origin.y + self.canvas_bounds.size.height,
            );
            let tl = self.camera.screen_to_world(origin, origin);
            let br = self.camera.screen_to_world(br_screen, origin);
            body.push_str(&format!(
                "可见区域（世界坐标）：x∈[{:.0}, {:.0}]，y∈[{:.0}, {:.0}]，缩放 {:.0}%\n",
                tl.x,
                br.x,
                tl.y,
                br.y,
                self.camera.zoom * 100.0
            ));
        }

        let snapshots = self.element_snapshot();
        if snapshots.is_empty() {
            body.push_str("画布为空，尚无任何元素。\n");
        } else {
            body.push_str(&format!("画布现有 {} 个元素：\n", snapshots.len()));
            for (i, e) in snapshots.iter().enumerate() {
                body.push_str(&format!("{}. {}\n", i + 1, e.summary()));
            }
        }

        // Slide pages: the model must know which page rects exist so new
        // content lands inside a page (never in the gap between pages).
        if !self.scene.pages.is_empty() {
            body.push_str(&format!(
                "幻灯片页面：共 {} 页（内容须画在对应页面矩形内）\n",
                self.scene.pages.len()
            ));
            for (i, p) in self.scene.pages.iter().enumerate() {
                body.push_str(&format!(
                    "第 {} 页「{}」：({:.0},{:.0}) {}×{}\n",
                    i + 1,
                    p.title,
                    p.x,
                    p.y,
                    p.w,
                    p.h
                ));
            }
        }

        // 素材模板库：模型必须知道有哪些可复用的角色/场景模板，才能在
        // 漫画等多格创作里保持人物与场景一致（同角色只 stamp 不重画）。
        let summaries = crate::scene::templates::list(&self.templates_dir());
        if !summaries.is_empty() {
            body.push_str("素材模板库（用 stamp_template 复用，保证人物/场景跨格一致）：\n");
            for t in &summaries {
                body.push_str(&format!("- {}\n", t.one_line()));
            }
        }

        body.push_str(&self.style_summary());
        body
    }

    /// One-line summary of the board's live style, for the runtime context.
    fn style_summary(&self) -> String {
        let s = &self.style;
        let fill = match s.background {
            Some(c) => format!("#{c:06x}"),
            None => "无填充".to_string(),
        };
        let dash = match s.stroke_style {
            StrokeStyle::Solid => "实线",
            StrokeStyle::Dashed => "虚线",
        };
        let opacity = if (s.opacity - 1.0).abs() < 0.001 {
            "不透明".to_string()
        } else {
            format!("透明度 {:.0}%", s.opacity * 100.0)
        };
        format!(
            "当前样式：描边 #{:06x}、线宽 {:.0}、粗糙度 {:.1}、{}、{}、{}",
            s.stroke, s.stroke_width, s.roughness, dash, fill, opacity
        )
    }

    /// World-space point at the center of the visible canvas.
    /// The world point in the middle of what the user can see: the centre of
    /// the visible area, not of the canvas as laid out — with the AI panel
    /// docked, the canvas's own centre is half a panel off what is in view.
    fn viewport_center_world(&self) -> WPoint {
        let vp = self.visible_area();
        let center_screen = point(
            vp.origin.x + vp.size.width * 0.5,
            vp.origin.y + vp.size.height * 0.5,
        );
        self.camera
            .screen_to_world(center_screen, self.canvas_origin())
    }

    // ------------------------------------------------------------------
    // AI panel

    fn toggle_ai_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(panel) = self.ai_panel.take() {
            // Closing: undo the pan applied on open (plus any accumulated
            // during resizing). The net shift to reverse is exactly the
            // panel's current width / 2: open panned -w0/2, each resize panned
            // -Δ/2, so the total is -w_current/2. The compact bar floats and
            // never displaced the camera, so nothing to undo there.
            if !panel.read(cx).is_compact() {
                let w = panel.read(cx).width();
                self.camera.pan_by_screen(px(w / 2.0), px(0.0));
            }
            // Respect an explicit close across restarts (default-open only
            // applies while the user hasn't turned it off).
            self.workspace.set_chat_prefs(false, self.chat_compact);
            self.ai_panel_width_px = crate::ai::panel::DEFAULT_WIDTH;
            self.sync_toast_margins(cx);
            cx.refresh_windows();
        } else {
            self.open_ai_panel(true, window, cx);
        }
        cx.notify();
    }

    /// Open the AI panel in the saved display mode. `compensate` pans the
    /// camera half the docked width so whatever was centered stays centered
    /// in the narrower visible area — right for a mid-session toggle, where
    /// the camera is framed for the panel-less view; wrong on startup, where
    /// the camera was just restored from the board file, already framed with
    /// the panel in exactly this mode.
    fn open_ai_panel(&mut self, compensate: bool, window: &mut Window, cx: &mut Context<Self>) {
        // Opening: the right-docked panel overlays the canvas, so the
        // visible canvas center jumps left by w/2. Pan the camera to
        // follow it, keeping whatever was centered still centered in the
        // (narrower) visible area - otherwise the focal content can end up
        // hidden behind the panel. Excalidraw does the same. Zoom is left
        // untouched (no need to fit + restore 100%). The compact bar
        // floats at the bottom and doesn't displace the canvas center.
        let weak = cx.weak_entity();
        let active_board = self.active_board_key();
        let compact = self.chat_compact;
        let panel = cx.new(|cx| AiPanel::new(weak, active_board, compact, window, cx));
        // Sync the width cache while the fresh entity is lease-free.
        self.ai_panel_width_px = if compact { 0.0 } else { panel.read(cx).width() };
        if compensate && !compact {
            let w = panel.read(cx).width();
            self.camera.pan_by_screen(px(-w / 2.0), px(0.0));
        }
        self.ai_panel = Some(panel);
        self.workspace.set_chat_prefs(true, self.chat_compact);
        self.sync_toast_margins(cx);
        cx.refresh_windows();
        cx.notify();
    }

    /// Current AI panel width (its live, user-resizable value), or the default
    /// if the panel is closed. Used to offset the toolbar / zoom bar so they
    /// never sit under the panel. The compact bar floats and reserves nothing.
    /// Served from the cache (see `ai_panel_width_px`) — a live entity read
    /// here would double-lease panic when canvas ops land mid-panel-update.
    fn ai_panel_width(&self) -> f32 {
        self.ai_panel_width_px
    }

    /// Refresh the cached panel width (called from the panel's resize-drag
    /// handler, which already holds the panel's update lease).
    pub fn note_ai_panel_width(&mut self, w: f32, cx: &mut Context<Self>) {
        self.ai_panel_width_px = w;
        self.sync_toast_margins(cx);
        cx.refresh_windows();
    }

    // Settings page

    /// Show the settings page overlay (menu-bar gear button, or the chat
    /// panel's model label). Closes any transient popups first so they can't
    /// float above the page, and re-syncs the fields from disk.
    pub fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.context_menu = None;
        self.context_menu_view = None;
        self.settings_open = true;
        self.settings_page
            .update(cx, |page, cx| page.open(window, cx));
        cx.notify();
    }

    /// Hide the settings page overlay (X button, or Esc via `cancel`).
    pub fn close_settings(&mut self, cx: &mut Context<Self>) {
        self.settings_open = false;
        cx.notify();
    }

    /// Called by the settings page after a successful save: push the new
    /// settings into the live AI panel so the model label and the next
    /// request pick them up.
    pub fn on_settings_saved(&mut self, cx: &mut Context<Self>) {
        if let Some(panel) = &self.ai_panel {
            panel.update(cx, |panel, cx| panel.reload_settings(cx));
        }
    }

    /// Mirror the panel's display mode (compact bar vs docked panel) so it
    /// survives close/reopen. The board re-layouts: the compact bar floats
    /// and must not reserve docked-panel space in the chrome.
    pub fn set_chat_compact(&mut self, compact: bool, panel_width: f32, cx: &mut Context<Self>) {
        self.chat_compact = compact;
        self.ai_panel_width_px = if compact { 0.0 } else { panel_width };
        // Switching between the floating compact bar and the docked panel
        // changes what covers the canvas by the panel's width; pan the camera
        // half of that so the centered content stays centered — the same
        // compensation toggle_ai_panel applies on open/close. The width is
        // passed in because this runs mid-panel-update: re-reading the panel
        // here would be a re-entrant borrow and panic.
        if compact {
            self.camera.pan_by_screen(px(panel_width / 2.0), px(0.0));
        } else {
            self.camera.pan_by_screen(px(-panel_width / 2.0), px(0.0));
        }
        self.sync_toast_margins(cx);
        cx.refresh_windows();
        self.workspace
            .set_chat_prefs(self.ai_panel.is_some(), compact);
        cx.notify();
    }

    // ------------------------------------------------------------------
    // Auto-update
    //
    // Network/IO runs on the shared tokio runtime (crate::ai::client::
    // tokio_runtime); results/progress ferry back through futures channels to
    // a GPUI `cx.spawn` task that updates `update_state` + `cx.notify()`. This
    // mirrors the AI streaming pattern (src/ai/panel.rs).

    /// Check the manifest for a newer version. Sets `update_state` and, if an
    /// update exists, starts a silent download. No-op while a check/download is
    /// already in flight or an update is already ready. When `silent` (the
    /// automatic startup poll), an up-to-date or error result doesn't raise a
    /// banner - only a real available update surfaces.
    fn check_for_updates(&mut self, cx: &mut Context<Self>, silent: bool) {
        use crate::updater::UpdateState;
        if matches!(
            self.update_state,
            UpdateState::Checking
                | UpdateState::Downloading { .. }
                | UpdateState::Installing
                | UpdateState::Ready { .. }
        ) {
            return;
        }
        self.update_state = UpdateState::Checking;
        cx.notify();

        let (tx, rx) = futures::channel::oneshot::channel();
        crate::ai::client::tokio_runtime().spawn(async move {
            let res = async {
                let manifest = crate::updater::fetch_manifest().await?;
                let entry = manifest
                    .current_platform()
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "no update entry for platform {}",
                            crate::updater::platform_key()
                        )
                    })?
                    .clone();
                let newer =
                    crate::updater::is_newer(&manifest.version, crate::updater::current_version())?;
                Ok::<_, anyhow::Error>(if newer {
                    Some((manifest.version, manifest.notes, entry.url, entry.signature))
                } else {
                    None
                })
            }
            .await;
            let _ = tx.send(res);
        });

        cx.spawn(async move |this, cx| {
            let res = rx.await;
            upd_trace(format!("check finished (silent={silent}): {res:?}"));
            this.update(cx, |this, cx| {
                use crate::updater::UpdateState;
                match res {
                    Ok(Ok(Some((version, notes, url, sig)))) => {
                        // Found a newer version - go straight into a silent
                        // download (no separate "available" banner state).
                        this.download_update(url, sig, version, notes, cx);
                    }
                    Ok(Ok(None)) => {
                        // Manual check: report via the bottom-left notice line
                        // (the bottom banner is gone); the silent startup poll
                        // stays invisible either way.
                        this.update_state = UpdateState::Idle;
                        if !silent {
                            let v = crate::updater::current_version();
                            this.set_notice(format!("已是最新版本 v{v}"), cx);
                        }
                        cx.notify();
                    }
                    Ok(Err(e)) => {
                        this.update_state = if silent {
                            UpdateState::Idle
                        } else {
                            UpdateState::Error {
                                message: e.to_string(),
                            }
                        };
                        cx.notify();
                    }
                    Err(_) => {
                        // Sender dropped (task cancelled) - back to idle.
                        this.update_state = UpdateState::Idle;
                        cx.notify();
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    /// Download + minisign-verify the artifact, then leave it `Ready` for the
    /// user to restart. `version`/`notes` are carried through to the `Ready`
    /// state for the restart banner.
    fn download_update(
        &mut self,
        url: String,
        signature: String,
        version: String,
        notes: String,
        cx: &mut Context<Self>,
    ) {
        use crate::updater::UpdateState;
        let ext = if cfg!(target_os = "macos") {
            "app.tar.gz"
        } else {
            "zip"
        };
        let dest =
            std::env::temp_dir().join(format!("boundless-update-{}.{}", std::process::id(), ext));
        self.update_state = UpdateState::Downloading { fraction: 0.0 };
        cx.notify();

        let (tx, rx) = futures::channel::mpsc::unbounded::<DownloadMsg>();
        let url_c = url.clone();
        let dest_c = dest.clone();
        let sig_c = signature.clone();
        upd_trace(format!("download begin: {url}"));
        crate::ai::client::tokio_runtime().spawn(async move {
            let tx2 = tx.clone();
            let res = crate::updater::download(&url_c, &dest_c, move |done, total| {
                let frac = if total > 0 {
                    done as f64 / total as f64
                } else {
                    0.0
                };
                let _ = tx2.unbounded_send(DownloadMsg::Progress(frac));
            })
            .await;
            let res = res.and_then(|()| crate::updater::verify(&dest_c, &sig_c).map(|()| dest_c));
            // "{e:#}" carries the full anyhow chain — the top context alone
            // ("download request") hides the actual cause.
            let _ = tx.unbounded_send(DownloadMsg::Done(res.map_err(|e| format!("{e:#}"))));
        });

        cx.spawn(async move |this, cx| {
            use futures::StreamExt;
            let mut rx = rx;
            while let Some(msg) = rx.next().await {
                match msg {
                    DownloadMsg::Progress(frac) => {
                        this.update(cx, |this, cx| {
                            this.update_state = UpdateState::Downloading { fraction: frac };
                            cx.notify();
                        })
                        .ok();
                    }
                    DownloadMsg::Done(res) => {
                        upd_trace(format!(
                            "download finished: {}",
                            res.as_ref()
                                .map(|a| a.display().to_string())
                                .unwrap_or_else(|e| format!("FAILED: {e}"))
                        ));
                        this.update(cx, |this, cx| {
                            this.update_state = match res {
                                Ok(artifact) => UpdateState::Ready {
                                    version: version.clone(),
                                    notes: notes.clone(),
                                    artifact,
                                },
                                Err(message) => UpdateState::Error { message },
                            };
                            cx.notify();
                        })
                        .ok();
                        break;
                    }
                }
            }
        })
        .detach();
    }

    /// Apply the downloaded artifact and restart. Runs `apply` on a background
    /// thread (it does file IO then exits); on success the process exits, on
    /// failure the error is surfaced.
    fn install_and_restart(&mut self, cx: &mut Context<Self>) {
        use crate::updater::UpdateState;
        let artifact = match &self.update_state {
            UpdateState::Ready { artifact, .. } => artifact.clone(),
            _ => return,
        };
        self.update_state = UpdateState::Installing;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { crate::updater::apply(&artifact) })
                .await;
            // apply() exits on success, so we only reach here on error.
            if let Err(e) = res {
                this.update(cx, |this, cx| {
                    this.update_state = UpdateState::Error {
                        message: e.to_string(),
                    };
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    /// Dismiss the current update state back to idle (e.g. user clicks "稍后").
    fn dismiss_update(&mut self, cx: &mut Context<Self>) {
        self.update_state = crate::updater::UpdateState::Idle;
        cx.notify();
    }
    /// True if `position` (window/content coordinates) lies over the AI panel.
    /// The panel docks against the right edge, so this is "right of the panel's
    /// left edge". Used to make the canvas's mouse/scroll handlers ignore events
    /// that the panel owns — without this, the canvas would steal focus on every
    /// click inside the panel (and would otherwise need stop_propagation on the
    /// panel root, which breaks gpui-component's text selection drag, since GPUI
    /// runs all mouse listeners — element handlers and TextView's selection
    /// listeners alike — through one loop that aborts on stop_propagation).
    fn over_ai_panel(
        &self,
        position: Point<Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        // While presenting the panel is hidden — clicks in that strip belong
        // to the canvas (flip/exit), not to an invisible panel.
        if self.ai_panel.is_none() || self.presenting.is_some() {
            return false;
        }
        let compact = self
            .ai_panel
            .as_ref()
            .is_some_and(|p| p.read(cx).is_compact());
        if compact {
            // The compact bar floats bottom-center: shield only its strip
            // (bar + status line), leaving the rest of the canvas free.
            let viewport = window.viewport_size();
            let win_h = f32::from(viewport.height);
            let win_w = f32::from(viewport.width);
            if f32::from(position.y) < win_h - 120.0 {
                return false;
            }
            let half = {
                // The bar centers over the canvas span (right of the open
                // explorer) — mirror render_compact's geometry.
                let explorer_left = if self.explorer_open {
                    Self::EXPLORER_W
                } else {
                    0.0
                };
                let span = win_w - explorer_left;
                crate::ai::panel::compact_bar_width(span) / 2.0 + 12.0
            };
            let center = win_w / 2.0
                + if self.explorer_open {
                    Self::EXPLORER_W / 2.0
                } else {
                    0.0
                };
            let left = (center - half).max(0.0);
            let right = (center + half).min(win_w);
            return f32::from(position.x) >= left && f32::from(position.x) <= right;
        }
        let panel_w = self.ai_panel_width();
        let win_right = f32::from(window.viewport_size().width);
        let panel_left = win_right - panel_w;
        f32::from(position.x) >= panel_left
    }

    /// The cursor the canvas should show right now. Centralized so both the
    /// render path and the on-modifiers-changed handler agree on it (the latter
    /// forces an immediate cursor update on Windows; see platform::refresh_cursor).
    fn cursor_style(&self) -> CursorStyle {
        if self.editing.is_some() {
            // While editing text, always show the text caret cursor.
            return CursorStyle::IBeam;
        }
        match (&self.drag, self.tool) {
            // A temporary (Shift-drag) freehand stroke is in progress: show the
            // same crosshair the Pen tool uses.
            (DragState::Freedraw { .. }, _) if self.temp_pen => CursorStyle::Crosshair,
            // A temporary (Ctrl-drag) canvas pan is in progress: show a hand.
            (DragState::Panning { .. }, _) if self.temp_pan => CursorStyle::PointingHand,
            // Hover hint while idle: holding Shift will sketch (crosshair) and
            // holding Ctrl will pan (hand), so reflect the pending gesture.
            (DragState::Idle, _) if self.modifiers.shift && self.tool != ActiveTool::Pen => {
                CursorStyle::Crosshair
            }
            (DragState::Idle, _)
                if (self.modifiers.control || self.modifiers.platform)
                    && self.tool != ActiveTool::Hand =>
            {
                CursorStyle::PointingHand
            }
            // GPUI's Windows backend doesn't implement OpenHand (it falls
            // back to the plain arrow), so use PointingHand which maps to
            // IDC_HAND there. Panning is a "grabbing" gesture; using the
            // hand cursor is the best available hint on Windows.
            (DragState::Panning { .. }, _) => CursorStyle::PointingHand,
            (DragState::Moving { .. }, _) => CursorStyle::PointingHand,
            (DragState::EditingPoint { .. }, _) => CursorStyle::PointingHand,
            (DragState::Resizing { handle, .. }, _) => match handle {
                crate::render::Handle::N | crate::render::Handle::S => CursorStyle::ResizeUpDown,
                crate::render::Handle::E | crate::render::Handle::W => CursorStyle::ResizeLeftRight,
                // Diagonal handles: GPUI's Windows backend doesn't map
                // ResizeUpLeftDownRight/ResizeUpRightDownLeft (they fall back
                // to Arrow). Use PointingHand so at least the cursor changes
                // and hints the handle is interactive.
                _ => CursorStyle::PointingHand,
            },
            // Hand tool: OpenHand isn't implemented on Windows (see the
            // Panning comment above), so use PointingHand to get a hand cursor.
            (_, ActiveTool::Hand) => CursorStyle::PointingHand,
            (_, ActiveTool::Select) => {
                if self.hover_point.is_some() {
                    CursorStyle::PointingHand
                } else if let Some(h) = self.hover_handle {
                    match h {
                        crate::render::Handle::N | crate::render::Handle::S => {
                            CursorStyle::ResizeUpDown
                        }
                        crate::render::Handle::E | crate::render::Handle::W => {
                            CursorStyle::ResizeLeftRight
                        }
                        // Diagonal handles fall back to a pointing hand (see
                        // the Resizing branch comment for why).
                        _ => CursorStyle::PointingHand,
                    }
                } else if self.hover_over_element {
                    CursorStyle::PointingHand
                } else {
                    CursorStyle::Arrow
                }
            }
            // Text tool: crosshair while sizing a box (editing shows IBeam via
            // the early branch above).
            (_, ActiveTool::Text) => CursorStyle::Crosshair,
            (_, ActiveTool::Eraser) => CursorStyle::PointingHand,
            _ => CursorStyle::Crosshair,
        }
    }

    /// Keep what is centred in the window centred when the window itself
    /// changes size — resized, maximized or restored, moved to a screen with
    /// another scale factor. The side panels pan the camera by half of what
    /// they take away; this is the same rule for the window's own edges.
    /// `presenting` fits each page itself, so it is left alone there.
    fn follow_viewport_resize(&mut self, viewport: Size<Pixels>, cx: &mut Context<Self>) {
        let size = (f32::from(viewport.width), f32::from(viewport.height));
        // The first real frame only records the size: the camera was restored
        // from the board file for the window as it opens. (A hidden window's
        // creation size does not count as one.)
        let seen = self.viewport_seen.filter(|(w, h)| *w > 1.0 && *h > 1.0);
        self.viewport_seen = Some(size);
        let Some((w, h)) = seen else {
            return;
        };
        if self.presenting.is_some() {
            return;
        }
        let (dw, dh) = (size.0 - w, size.1 - h);
        if dw.abs() >= 0.5 || dh.abs() >= 0.5 {
            self.camera.pan_by_screen(px(dw / 2.0), px(dh / 2.0));
            cx.notify();
        }
    }

    /// Keep the app's toasts clear of the board's chrome: below the toolbar,
    /// and to the left of the AI panel while it is docked on the right. The
    /// kit anchors them to the window's top-right corner, which put them on
    /// top of the panel's header buttons and of the toolbar's right end.
    ///
    /// Called whenever what covers the canvas changes, and from `render`: a
    /// theme switch reloads the kit's notification settings.
    fn sync_toast_margins(&self, cx: &mut App) {
        let panel = if self.ai_panel.is_some() && !self.chat_compact {
            self.ai_panel_width()
        } else {
            0.0
        };
        place_toasts(panel, cx);
    }

    /// The portion of the canvas that is actually visible. The canvas element
    /// is already inset under the left explorer (see render), and the AI panel
    /// docks over the right edge, so when the panel is open the drawable
    /// region excludes the panel width. Zoom reset / fit / button-zoom should
    /// anchor on *this* rect (not the full window) so they behave relative to
    /// what the user can actually see. While presenting the panel is not
    /// rendered, so the full canvas counts — subtracting the hidden panel's
    /// width centered every page fit in a one-panel-too-narrow region and the
    /// slide sat half a panel off-center.
    fn viewport_bounds(&self, _cx: &mut Context<Self>) -> Bounds<Pixels> {
        self.visible_area()
    }

    /// The same, for callers that already hold the view and no context.
    fn visible_area(&self) -> Bounds<Pixels> {
        let mut b = self.canvas_bounds;
        if self.ai_panel.is_some() && self.presenting.is_none() {
            let panel_w = self.ai_panel_width();
            b.size.width = (b.size.width - px(panel_w)).max(px(1.0));
        }
        b
    }

    // ------------------------------------------------------------------
    // persistence

    /// Serialize the current scene to `path`. The single write path shared by
    /// manual save, autosave, and board creation.
    fn write_scene_to(&self, path: &Path) -> anyhow::Result<()> {
        let file = SceneFile::new(&self.scene, self.camera);
        let file = SceneFile {
            show_grid: self.show_grid,
            background: self.canvas_background,
            texture: self.canvas_texture,
            pages: self.scene.pages.clone(),
            ..file
        };
        let json = serde_json::to_string_pretty(&file)?;
        std::fs::write(path, json)?;
        Ok(())
    }

    /// Autosave tick (runs every 1.5s): write the scene when dirty and the
    /// board lives in the workspace. Silent on success — only failures surface
    /// a notice.
    fn autosave_tick(&mut self, cx: &mut Context<Self>) {
        if !self.dirty {
            return;
        }
        if let Some(path) = self.file_path.clone() {
            match self.write_scene_to(&path) {
                Ok(()) => self.dirty = false,
                Err(e) => self.set_notice(format!("自动保存失败: {e}"), cx),
            }
        }
    }

    /// Flush the scene to its file if dirty. Used before board/workspace
    /// switches and on window close.
    pub fn save_if_dirty(&mut self) {
        if self.dirty {
            self.autosave_tick_to_disk();
        }
    }

    /// save_if_dirty's body without the context-taking notice path (used from
    /// contexts without a GPUI context, e.g. the window-close hook).
    fn autosave_tick_to_disk(&mut self) {
        if let Some(path) = self.file_path.clone() {
            if self.write_scene_to(&path).is_ok() {
                self.dirty = false;
            }
        }
    }

    /// Save the board. A board with a file writes in place (this is what
    /// autosave does too); an untitled board saves straight into the
    /// workspace root under an auto-generated name — no dialog. The
    /// workspace is the save location by design; moving/renaming files
    /// happens in the OS, and the classic 打开 dialog still accepts any
    /// path for opening.
    // ------------------------------------------------------------------
    // embedded images (图片元素：粘贴 / 插入文件 / agent add_image 共用)
    // ------------------------------------------------------------------

    /// Embed an image from raw bytes: stores the asset and adds an Image
    /// element centered in the current viewport, scaled down (aspect kept)
    /// to at most ~45% of the visible world extent, never upscaled.
    fn insert_image_bytes(
        &mut self,
        bytes: &[u8],
        ext: &str,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<ElementId> {
        let decoded =
            image::load_from_memory(bytes).map_err(|e| anyhow::anyhow!("图片解码失败: {e}"))?;
        let (iw, ih) = (
            decoded.width().max(1) as f64,
            decoded.height().max(1) as f64,
        );
        let asset = self
            .assets
            .store(bytes, ext)
            .map_err(|e| anyhow::anyhow!("写入图片资源失败: {e}"))?;

        let vis = self.visible_world_bounds(cx);
        let (w, h) = fit_image(iw, ih, vis.w * 0.45, vis.h * 0.45);
        let x = vis.center().x - w / 2.0;
        let y = vis.center().y - h / 2.0;

        self.history.record(&self.scene);
        let el = Element::new(
            ElementKind::Image { asset },
            WBounds::new(x, y, w, h),
            ElementStyle::default(),
        );
        let id = el.id;
        self.scene.add(el);
        self.selection = vec![id];
        self.mark_dirty();
        cx.notify();
        Ok(id)
    }

    /// Insert from a file on disk (文件对话框与 agent add_image 共用)。
    fn insert_image_file(
        &mut self,
        path: &Path,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<ElementId> {
        let bytes = std::fs::read(path)
            .map_err(|e| anyhow::anyhow!("读取图片失败 {}: {e}", path.display()))?;
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("png")
            .to_string();
        self.insert_image_bytes(&bytes, &ext, cx)
    }

    /// World-space rect of the visible canvas (with a small margin), shared
    /// by zoom-reset fitting and image insertion placement.
    fn visible_world_bounds(&self, _cx: &mut Context<Self>) -> WBounds {
        let origin = self.canvas_origin();
        // viewport_bounds 已扣除左侧目录内缩与右侧停靠的 AI 面板：AI 的默认
        // 落点会居中在用户真正看得见的区域，不会藏到面板后面。
        let vp = self.viewport_bounds(_cx);
        let tl = self.camera.screen_to_world(vp.origin, origin);
        let br = self.camera.screen_to_world(
            point(vp.origin.x + vp.size.width, vp.origin.y + vp.size.height),
            origin,
        );
        WBounds::from_corners(tl, br)
    }

    /// 插入位图画布：视图中央放置一块暖纸底的光栅画板（默认 480×320
    /// 世界单位，上限为可见范围的 60%）。插入后自动选中，样式栏随即
    /// 给出水彩/钢笔/飞白笔刷选择。
    fn insert_canvas(&mut self, cx: &mut Context<Self>) {
        let vis = self.visible_world_bounds(cx);
        let w = 480.0_f64.min(vis.w * 0.6).max(120.0);
        let h = 320.0_f64.min(vis.h * 0.6).max(80.0);
        let (x, y) = (vis.center().x - w / 2.0, vis.center().y - h / 2.0);
        self.history.record(&self.scene);
        let style = ElementStyle {
            background: Some(0xfffdf6),
            ..ElementStyle::default()
        };
        let el = Element::new(
            ElementKind::Canvas {
                strokes: Vec::new(),
            },
            WBounds::new(x, y, w, h),
            style,
        );
        let id = el.id;
        self.scene.add(el);
        self.selection = vec![id];
        self.mark_dirty();
        cx.notify();
    }

    /// 插入图片：文件对话框选择后嵌入当前画布。
    fn insert_image_via_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_editing(window, cx);
        // Same rule as `open`: the picker runs in a detached task so the
        // modal loop never pumps tasks while an entity borrow is held.
        cx.spawn(async move |this, cx| {
            let dialog = rfd::FileDialog::new()
                .add_filter("图片", &["png", "jpg", "jpeg", "gif", "webp", "bmp"]);
            if let Some(path) = dialog.pick_file() {
                this.update(cx, |this, cx| {
                    if let Err(e) = this.insert_image_file(&path, cx) {
                        eprintln!("[image] 插入失败: {e}");
                    }
                })
                .ok();
            }
        })
        .detach();
    }

    /// 粘贴：剪贴板是图片（截图/复制的图像）时嵌入画布；是文本且恰好是
    /// 一个存在的图片文件路径时，嵌入该文件。其余情况忽略（文本粘贴属于
    /// 文本编辑器）。
    fn paste_image(&mut self, cx: &mut Context<Self>) {
        let Some(item) = cx.read_from_clipboard() else {
            return;
        };
        for entry in item.entries() {
            match entry {
                ClipboardEntry::Image(img) => {
                    let ext = match img.format {
                        ImageFormat::Png => "png",
                        ImageFormat::Jpeg => "jpg",
                        ImageFormat::Gif => "gif",
                        ImageFormat::Webp => "webp",
                        ImageFormat::Bmp => "bmp",
                        _ => "png",
                    };
                    if let Err(e) = self.insert_image_bytes(&img.bytes, ext, cx) {
                        eprintln!("[image] 粘贴失败: {e}");
                    }
                    return;
                }
                ClipboardEntry::ExternalPaths(_) => {
                    // Dragged-in file lists aren't paste-able images; ignore
                    // (file drops have their own handler).
                }
                ClipboardEntry::String(s) => {
                    let t = s.text().trim();
                    if !t.is_empty() && t.starts_with('/') {
                        let path = PathBuf::from(t);
                        let is_img = path
                            .extension()
                            .and_then(|e| e.to_str())
                            .map(|e| {
                                matches!(
                                    e.to_ascii_lowercase().as_str(),
                                    "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp"
                                )
                            })
                            .unwrap_or(false);
                        if is_img && path.is_file() {
                            if let Err(e) = self.insert_image_file(&path, cx) {
                                eprintln!("[image] 粘贴失败: {e}");
                            }
                            return;
                        }
                    }
                }
            }
        }
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let path = match self.file_path.clone() {
            Some(path) => path,
            None => match self.workspace.free_board_path(None) {
                Ok(path) => path,
                Err(e) => {
                    self.set_notice(format!("保存失败: {e}"), cx);
                    return;
                }
            },
        };
        self.finish_save(path, cx);
    }

    /// Write the scene to `path` and mark it the board's home file.
    fn finish_save(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        match self.write_scene_to(&path) {
            Ok(()) => {
                self.file_path = Some(path.clone());
                self.dirty = false;
                // A board saved anywhere becomes workspace-managed from here
                // on (autosave takes over), so remember it for resume.
                if let Some(key) = self.active_board_key() {
                    self.workspace.set_last_board(Some(&key));
                }
                self.set_notice(format!("已保存到 {}", path.display()), cx);
            }
            Err(e) => self.set_notice(format!("保存失败: {e}"), cx),
        }
        cx.notify();
    }

    fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_editing(window, cx);
        // Same rule as `save`: the picker runs in a detached task so the
        // modal loop never pumps tasks while an entity borrow is held.
        cx.spawn(async move |this, cx| {
            let dialog = rfd::FileDialog::new().add_filter("Boundless 场景", &["boundless"]);
            if let Some(path) = dialog.pick_file() {
                this.update(cx, |this, cx| this.open_board_inner(path, cx))
                    .ok();
            }
        })
        .detach();
    }

    /// Open a specific conversation from the explorer's session level: open
    /// its board first (if not active), surface the AI panel, and switch the
    /// panel to that session.
    pub fn open_session(
        &mut self,
        rel: String,
        session_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.switch_refused(cx) {
            return;
        }
        if self.active_board_key().as_deref() != Some(rel.as_str()) {
            let path = self.workspace.root().join(&rel);
            self.open_board(path, window, cx);
        }
        if self.ai_panel.is_none() {
            self.toggle_ai_panel(window, cx);
        }
        if let Some(panel) = &self.ai_panel {
            panel.update(cx, |panel, cx| panel.activate_session(session_id, cx));
        }
        cx.notify();
    }

    /// Start a brand-new conversation for the given board (explorer ＋
    /// button): open the board if needed, surface the AI panel, and reset the
    /// panel to a fresh session bound to that board.
    pub fn new_session_for(&mut self, rel: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.switch_refused(cx) {
            return;
        }
        if self.active_board_key().as_deref() != Some(rel.as_str()) {
            let path = self.workspace.root().join(&rel);
            self.open_board(path, window, cx);
        }
        if self.ai_panel.is_none() {
            self.toggle_ai_panel(window, cx);
        }
        if let Some(panel) = &self.ai_panel {
            panel.update(cx, |panel, cx| panel.start_new_session(cx));
        }
        // Reveal the fresh conversation under its board right away (the
        // render-time injection shows it even before its first message).
        self.explorer_expanded.insert(rel.clone());
        self.set_notice("已新建对话", cx);
        cx.notify();
    }

    /// The workspace-relative key of the open board (session-binding key /
    /// last-board resume path). None on an untitled board.
    pub fn active_board_key(&self) -> Option<String> {
        self.file_path
            .as_ref()
            .and_then(|p| workspace::rel_key(self.workspace.root(), p))
    }

    /// The active workspace root (for the settings page display).
    pub fn workspace_root(&self) -> &Path {
        self.workspace.root()
    }

    /// True while the AI panel is mid-run. Board/workspace switches are
    /// refused then: the in-flight reply must land in the session it started
    /// with, not the one the user switched to.
    fn switch_refused(&mut self, cx: &mut Context<Self>) -> bool {
        let streaming = self
            .ai_panel
            .as_ref()
            .is_some_and(|p| p.read(cx).is_streaming());
        if streaming {
            self.set_notice("AI 正在创作，请等待完成或先停止再切换白板", cx);
        }
        streaming
    }

    /// Start an empty, untitled board. Untitled boards autosave only after
    /// they're saved somewhere (nowhere to write to before that).
    pub fn new_board(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.switch_refused(cx) {
            return;
        }
        self.save_if_dirty();
        self.commit_editing(window, cx);
        self.reset_board_state();
        self.workspace.set_last_board(None);
        if let Some(panel) = &self.ai_panel {
            panel.update(cx, |panel, cx| panel.set_active_board(None, cx));
        }
        // New boards start with the conversation UI open (compact bottom bar
        // by default — the agent's work is watched on the canvas).
        if self.ai_panel.is_none() {
            self.toggle_ai_panel(window, cx);
        }
        self.set_notice("已新建白板（保存后自动保存生效）", cx);
        cx.notify();
    }

    /// Open a board file from the workspace (or anywhere) and bind the AI
    /// panel to it. Flushes the current board first.
    pub fn open_board(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_editing(window, cx);
        self.open_board_inner(path, cx);
    }

    /// Like `open_board` but without the text-edit commit — used from the
    /// deferred file-picker task where no `Window` is available. Safe: the
    /// modal picker blocks all canvas interaction, so no editing session can
    /// start between the caller's commit and this.
    fn open_board_inner(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.switch_refused(cx) {
            return;
        }
        self.save_if_dirty();
        self.renaming = None;
        match self.load_board_file(&path) {
            Ok(()) => {
                let key = self.active_board_key();
                self.workspace.set_last_board(key.as_deref());
                if let Some(panel) = &self.ai_panel {
                    panel.update(cx, |panel, cx| panel.set_active_board(key, cx));
                }
                let name = path
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| path.display().to_string());
                self.set_notice(format!("已打开 {name}"), cx);
            }
            Err(e) => self.set_notice(format!("打开失败: {e}"), cx),
        }
        cx.notify();
    }

    /// Low-level scene restore from a board file. Also used at startup for
    /// the resume-on-open flow (no panel to rebind yet).
    fn load_board_file(&mut self, path: &Path) -> anyhow::Result<()> {
        let json = std::fs::read_to_string(path)?;
        let file = SceneFile::parse(&json)?;
        self.scene.restore(file.elements);
        self.scene.pages = file.pages;
        self.camera = file.camera;
        self.auto_fit = false;
        self.auto_fit_rect = None;
        self.show_grid = file.show_grid;
        self.canvas_background = file.background;
        self.selection.clear();
        self.history = History::new();
        self.file_path = Some(path.to_path_buf());
        self.dirty = false;
        Ok(())
    }

    /// Clear the board back to a fresh untitled state (shared by 新建白板 and
    /// workspace switches).
    fn reset_board_state(&mut self) {
        self.renaming = None;
        self.scene.restore(Vec::new());
        self.scene.pages = Vec::new();
        self.camera = Camera::default();
        self.auto_fit = false;
        self.auto_fit_rect = None;
        self.show_grid = false;
        self.canvas_background = None;
        self.selection.clear();
        self.history = History::new();
        self.file_path = None;
        self.dirty = false;
    }

    /// Point the app at a new workspace directory: session storage moves to
    /// `<root>/.boundless/`, the current board is flushed and replaced by a
    /// fresh untitled one, and the explorer tree re-scans.
    pub fn switch_workspace(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        if self.switch_refused(cx) {
            return;
        }
        self.save_if_dirty();
        self.reset_board_state();
        self.workspace = Workspace::with_root(root);
        if let Err(e) = self.workspace.activate() {
            self.set_notice(format!("切换工作区失败: {e}"), cx);
            return;
        }
        self.explorer_nodes = self.workspace.scan();
        self.explorer_expanded.clear();
        self.explorer_seeded = false;
        if let Some(panel) = &self.ai_panel {
            panel.update(cx, |panel, cx| panel.set_active_board(None, cx));
        }
        self.set_notice(
            format!("工作区已切换至 {}", self.workspace.root().display()),
            cx,
        );
        cx.notify();
    }

    // ------------------------------------------------------------------
    // explorer (workspace tree panel)

    /// Toggle the left explorer panel. Opening re-scans the workspace so the
    /// tree reflects external file changes.
    pub fn toggle_explorer(&mut self, cx: &mut Context<Self>) {
        self.explorer_open = !self.explorer_open;
        self.explorer_hover = None;
        // The canvas insets by EXPLORER_W under the panel (see render), which
        // shifts everything on screen a full panel width toward the sidebar.
        // Pan half of that back so whatever was centered stays centered in
        // the visible area — the same open/close pan the docked AI panel does.
        let half = px(Self::EXPLORER_W / 2.0);
        if self.explorer_open {
            self.rescan_explorer();
            self.camera.pan_by_screen(-half, px(0.0));
        } else {
            self.camera.pan_by_screen(half, px(0.0));
        }
        // The compact chat bar centers over the canvas area too; it renders
        // from the panel entity, which won't repaint on the board's notify.
        if let Some(panel) = &self.ai_panel {
            panel.update(cx, |_, cx| cx.notify());
        }
        cx.notify();
    }

    /// Width the explorer reserves on the left edge (0 when closed). The AI
    /// panel's compact bar reads this to center over the same canvas area
    /// `render_toolbar` centers over, so the two stay aligned as the sidebar
    /// opens and closes.
    pub fn explorer_reserved_width(&self) -> f32 {
        if self.explorer_open {
            Self::EXPLORER_W
        } else {
            0.0
        }
    }

    /// Explorer width in px (fixed; no resize handle — the AI panel's
    /// resize drag was the only user request so far).
    const EXPLORER_W: f32 = 236.0;

    fn rescan_explorer(&mut self) {
        // Any pending inline edit refers to a tree that's about to change.
        self.renaming = None;
        self.explorer_nodes = self.workspace.scan();
        // Group sessions by board so the tree can render them as an
        // expandable level under each board file.
        self.explorer_sessions = group_sessions_by_board();
        // First open: root-level folders start expanded so the tree doesn't
        // read as empty. After that the user's collapse/expand wins.
        if !self.explorer_seeded {
            self.explorer_seeded = true;
            let roots = self
                .explorer_nodes
                .iter()
                .filter_map(|n| match n {
                    workspace::Node::Folder { rel, .. } => Some(rel.clone()),
                    _ => None,
                })
                .collect::<Vec<_>>();
            for rel in roots {
                self.explorer_expanded.insert(rel);
            }
        }
    }

    /// Create a board file under `folder_rel` (None = workspace root) and
    /// open it — creation and "open for editing" are one gesture.
    pub fn create_board_in(
        &mut self,
        folder_rel: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.switch_refused(cx) {
            return;
        }
        match self.workspace.create_board(folder_rel.as_deref()) {
            Ok(path) => {
                self.rescan_explorer();
                self.open_board(path, window, cx);
                // New boards start with the conversation UI open.
                if self.ai_panel.is_none() {
                    self.toggle_ai_panel(window, cx);
                }
            }
            Err(e) => self.set_notice(format!("创建白板失败: {e}"), cx),
        }
    }

    /// Create a subfolder under `folder_rel` (None = workspace root).
    pub fn create_folder_in(&mut self, folder_rel: Option<String>, cx: &mut Context<Self>) {
        match self.workspace.create_folder(folder_rel.as_deref()) {
            Ok(_) => self.rescan_explorer(),
            Err(e) => self.set_notice(format!("创建文件夹失败: {e}"), cx),
        }
        cx.notify();
    }

    /// Rebuild the explorer's per-board session index (the tree's session
    /// level). Cheap enough to run per conversation turn.
    pub fn refresh_explorer_sessions(&mut self, cx: &mut Context<Self>) {
        self.explorer_sessions = group_sessions_by_board();
        cx.notify();
    }

    /// Sessions displayed under a board row: the stored ones plus, for the
    /// active board, the panel's current session even before its first
    /// message has persisted it to disk (sessions are lazy-created).
    fn explorer_board_sessions(&self, rel: &str, cx: &App) -> Vec<SessionMeta> {
        let mut list = self.explorer_sessions.get(rel).cloned().unwrap_or_default();
        if self.active_board_key().as_deref() == Some(rel) {
            if let Some(panel) = &self.ai_panel {
                let sid = panel.read(cx).active_session_id().to_string();
                if !list.iter().any(|s| s.id == sid) {
                    list.insert(
                        0,
                        SessionMeta {
                            id: sid,
                            preview: "新对话".to_string(),
                            mtime: std::time::SystemTime::now(),
                            count: 0,
                            board: Some(rel.to_string()),
                        },
                    );
                }
            }
        }
        list
    }

    /// Does the given window position land on the explorer panel? Same
    /// geometric-shield pattern as `over_ai_panel`.
    fn over_explorer(&self, position: Point<Pixels>) -> bool {
        self.explorer_open && position.x < px(Self::EXPLORER_W)
    }

    /// Begin inline-renaming a board/folder row: swap the label for the
    /// shared rename input, pre-filled with the current name and focused.
    fn start_renaming(
        &mut self,
        rel: String,
        is_folder: bool,
        current: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.renaming = Some(ExplorerRename { rel, is_folder });
        self.explorer_rename_input.update(cx, |state, cx| {
            state.set_value(current, window, cx);
            state.focus(window, cx);
        });
        cx.notify();
    }

    /// Apply the inline rename: rename on disk, re-bind the conversation
    /// sessions, remap the active board / expanded folders / resume path.
    fn commit_renaming(&mut self, cx: &mut Context<Self>) {
        let Some(renaming) = self.renaming.take() else {
            return;
        };
        let name = self
            .explorer_rename_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        // No-op when the name didn't change.
        let old_name = Path::new(&renaming.rel)
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        if name == old_name {
            cx.notify();
            return;
        }
        // Renaming the board the AI is currently drawing into would yank the
        // conversation out from under the in-flight reply.
        let active_rel = self.active_board_key();
        let affects_active = active_rel.as_deref().is_some_and(|active| {
            if renaming.is_folder {
                active == renaming.rel || active.starts_with(&format!("{}/", renaming.rel))
            } else {
                active == renaming.rel
            }
        });
        if affects_active && self.switch_refused(cx) {
            return;
        }
        match self.workspace.rename(&renaming.rel, &name) {
            Ok(new_abs) => {
                let new_rel = workspace::rel_key(self.workspace.root(), &new_abs)
                    .unwrap_or_else(|| new_abs.display().to_string());
                if renaming.is_folder {
                    store_rebind(&renaming.rel, &new_rel, true);
                    // Folder rows below the old path keep their expansion.
                    let marker = format!("{}/", renaming.rel);
                    self.explorer_expanded = self
                        .explorer_expanded
                        .iter()
                        .map(|k| {
                            if k == &renaming.rel {
                                new_rel.clone()
                            } else if k.starts_with(&marker) {
                                format!("{new_rel}{}", &k[renaming.rel.len()..])
                            } else {
                                k.clone()
                            }
                        })
                        .collect();
                } else {
                    store_rebind(&renaming.rel, &new_rel, false);
                    // An expanded session level follows the renamed board.
                    if self.explorer_expanded.remove(&renaming.rel) {
                        self.explorer_expanded.insert(new_rel.clone());
                    }
                }
                if affects_active {
                    let new_active = if renaming.is_folder
                        && active_rel.as_deref() != Some(renaming.rel.as_str())
                    {
                        format!("{new_rel}{}", &active_rel.unwrap()[renaming.rel.len()..])
                    } else {
                        new_rel.clone()
                    };
                    self.file_path = Some(self.workspace.root().join(&new_active));
                    self.workspace.set_last_board(Some(&new_active));
                    if let Some(panel) = &self.ai_panel {
                        panel.update(cx, |panel, cx| {
                            panel.set_active_board(Some(new_active.clone()), cx)
                        });
                    }
                }
                self.rescan_explorer();
                self.set_notice(format!("已重命名为 {name}"), cx);
            }
            Err(e) => {
                self.rescan_explorer();
                self.set_notice(format!("重命名失败: {e}"), cx);
            }
        }
        cx.notify();
    }

    /// The left explorer panel: header (title + create buttons), the
    /// workspace tree, and a footer naming the workspace root.
    fn render_explorer(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = crate::theme::chrome(cx);
        // The tree's rows are rebuilt whenever what they show has changed
        // since the last build: a rescan, a conversation added, a level
        // toggled, another board opened.
        let (items, sig) = self.explorer_tree_items(cx);
        if sig != self.explorer_tree_sig {
            self.explorer_tree_sig = sig;
            let active = self.active_board_key().map(SharedString::from);
            self.explorer_tree.update(cx, |state, cx| {
                state.set_items(items, cx);
                // The active board is the tree's selected row. Behind a
                // collapsed folder it stays hidden — selecting it there would
                // expand the folder the pointer just closed.
                if let Some(ix) = active.as_ref().and_then(|id| state.index_of(id)) {
                    state.set_selected_index(Some(ix), cx);
                }
            });
        }
        let view = cx.entity();
        // The tree marks the selected row itself (`ListItem::selected`); the
        // row builder only supplies the content.
        let rows = Tree::new(
            &self.explorer_tree,
            move |_, entry, _selected, window, cx| Self::explorer_row(&view, entry, window, cx),
        )
        .p_1();

        // Header: 新建白板 / 新建文件夹 in the workspace root. Its content
        // starts below whatever owns the top-left corner on this platform —
        // the native traffic lights on macOS, the in-app menu bar on Windows.
        let top_inset = if cfg!(target_os = "macos") {
            28.0
        } else {
            MENU_BAR_HEIGHT
        };
        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .px_3()
            .pt(px(top_inset))
            .h(px(42.0 + top_inset))
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("无界白板"),
            )
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        Button::new("explorer-new-board")
                            .small()
                            .ghost()
                            .label("＋白板")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.create_board_in(None, window, cx);
                            })),
                    )
                    .child(
                        Button::new("explorer-new-folder")
                            .small()
                            .ghost()
                            .label("＋文件夹")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.create_folder_in(None, cx);
                            })),
                    ),
            );

        // Footer: where the workspace (and its .boundless data) lives.
        let footer = div()
            .px_3()
            .py_2()
            .border_t_1()
            .border_color(theme.border)
            .child(
                div().text_xs().text_color(theme.muted_foreground).child(
                    div()
                        .truncate()
                        .child(format!("{}", self.workspace.root().display())),
                ),
            );

        div()
            .id("explorer")
            .test_support()
            .absolute()
            .top_0()
            .bottom_0()
            .left_0()
            .w(px(Self::EXPLORER_W))
            .bg(theme.background)
            .border_r_1()
            .border_color(theme.border)
            .cursor(CursorStyle::Arrow)
            .flex()
            .flex_col()
            .child(header)
            .child(div().flex_1().min_h_0().child(rows))
            .child(footer)
    }

    /// The explorer's rows as tree items — a folder or board by its
    /// workspace-relative path, a conversation as
    /// `explorer-session::<board path>::<session id>` — with a hash of
    /// everything they were built from: the scan, the conversations, the
    /// expanded levels, the active board.
    fn explorer_tree_items(&self, cx: &App) -> (Vec<TreeItem>, u64) {
        let mut hasher = DefaultHasher::new();
        let roots = self
            .explorer_nodes
            .iter()
            .map(|node| self.explorer_tree_item(node, &mut hasher, cx))
            .collect();
        let mut expanded: Vec<&str> = self.explorer_expanded.iter().map(String::as_str).collect();
        expanded.sort_unstable();
        expanded.hash(&mut hasher);
        self.active_board_key().hash(&mut hasher);
        (roots, hasher.finish())
    }

    fn explorer_tree_item(
        &self,
        node: &workspace::Node,
        hasher: &mut DefaultHasher,
        cx: &App,
    ) -> TreeItem {
        match node {
            workspace::Node::Folder {
                name,
                rel,
                children,
            } => {
                let expanded = self.explorer_expanded.contains(rel);
                (rel, name, expanded).hash(hasher);
                // `folder` also marks an empty one, which has no children to
                // say so by itself.
                children.iter().fold(
                    TreeItem::new(rel.clone(), name.clone())
                        .expanded(expanded)
                        .folder(true),
                    |item, child| item.child(self.explorer_tree_item(child, hasher, cx)),
                )
            }
            workspace::Node::Board { name, rel } => {
                let sessions = self.explorer_board_sessions(rel, cx);
                let expanded = !sessions.is_empty() && self.explorer_expanded.contains(rel);
                (rel, name, expanded).hash(hasher);
                let mut item = TreeItem::new(rel.clone(), name.clone()).expanded(expanded);
                for session in &sessions {
                    (session.id.as_str(), session.preview.as_str(), session.count).hash(hasher);
                    item = item.child(TreeItem::new(
                        explorer_session_id(rel, &session.id),
                        session.preview.clone(),
                    ));
                }
                item
            }
        }
    }

    /// The scanned node at a workspace-relative path, if any.
    fn explorer_node(&self, rel: &str) -> Option<&workspace::Node> {
        fn find<'a>(nodes: &'a [workspace::Node], rel: &str) -> Option<&'a workspace::Node> {
            for node in nodes {
                match node {
                    workspace::Node::Folder {
                        rel: here,
                        children,
                        ..
                    } => {
                        if here == rel {
                            return Some(node);
                        }
                        if let Some(found) = find(children, rel) {
                            return Some(found);
                        }
                    }
                    workspace::Node::Board { rel: here, .. } => {
                        if here == rel {
                            return Some(node);
                        }
                    }
                }
            }
            None
        }
        find(&self.explorer_nodes, rel)
    }

    /// A click on a folder or board row. Folders are their own toggle. A
    /// board with conversations toggles its session level on a single click
    /// and opens on a double-click (a session row opens board + session in
    /// one hit); a board with no conversations opens on a single click —
    /// there's nothing to toggle.
    fn explorer_row_clicked(
        &mut self,
        rel: String,
        is_folder: bool,
        has_sessions: bool,
        event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let double_click = match event {
            ClickEvent::Mouse(click) => click.up.click_count > 1,
            ClickEvent::Keyboard(_) => false,
            // Touch taps don't carry a click count; treat as single (toggle),
            // never the double-click open.
            ClickEvent::Touch(_) => false,
        };
        let toggles = is_folder || (has_sessions && !double_click);
        let opens_board = !is_folder && (!has_sessions || double_click);
        if toggles && !self.explorer_expanded.remove(&rel) {
            self.explorer_expanded.insert(rel.clone());
        }
        if opens_board {
            let path = self.workspace.root().join(&rel);
            self.open_board(path, window, cx);
        }
        cx.notify();
    }

    /// Note which explorer row the pointer is on. Its ＋ and ✎ show only
    /// then, keeping the resting tree quiet.
    fn set_explorer_hover(&mut self, hovered: bool, rel: &str, cx: &mut Context<Self>) {
        let next = if hovered {
            Some(rel.to_string())
        } else if self.explorer_hover.as_deref() == Some(rel) {
            None
        } else {
            return;
        };
        self.explorer_hover = next;
        cx.notify();
    }

    /// One explorer row for the kit tree. Rows handle their own clicks and
    /// keep them from the tree, which would take a click as selecting the
    /// row: the tree's selection is the active board and nothing else.
    fn explorer_row(
        view: &Entity<Self>,
        entry: &TreeEntry,
        _window: &mut Window,
        cx: &mut App,
    ) -> ListItem {
        let this = view.read(cx);
        let theme = crate::theme::chrome(cx);
        let id = entry.item().id.clone();
        let label = entry.item().label.clone();
        let depth = entry.depth() as f32;

        // A conversation: one level under its board, starting under the
        // board's name. The bot icon itself marks the level.
        if let Some(rest) = id.strip_prefix("explorer-session::") {
            let (rel, sid) = rest.rsplit_once("::").unwrap_or((rest, ""));
            let (rel, sid) = (rel.to_string(), sid.to_string());
            let session = this
                .explorer_board_sessions(&rel, cx)
                .into_iter()
                .find(|s| s.id == sid);
            let is_current = this.active_board_key().as_deref() == Some(rel.as_str())
                && this
                    .ai_panel
                    .as_ref()
                    .is_some_and(|p| p.read(cx).active_session_id() == sid.as_str());
            let ink = if is_current {
                theme.primary
            } else {
                theme.muted_foreground
            };
            return ListItem::new(id)
                .h_6()
                .py_0()
                .px_0()
                .pl(px(6.0 + 14.0 * depth + 14.0))
                .pr_1()
                .rounded_md()
                .text_xs()
                .text_color(ink)
                .on_click({
                    let view = view.clone();
                    let (rel, sid) = (rel.clone(), sid.clone());
                    move |_, window, cx| {
                        cx.stop_propagation();
                        view.update(cx, |this, cx| {
                            this.open_session(rel.clone(), sid.clone(), window, cx)
                        });
                    }
                })
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .gap_1()
                        .child(Icon::new(IconName::Bot).text_color(ink))
                        .child(div().flex_1().min_w_0().truncate().child(label))
                        // The count sits apart in a lighter shade so the
                        // preview text stays the anchor.
                        .when_some(session, |row, session| {
                            row.child(
                                div()
                                    .flex_shrink_0()
                                    .text_color(theme.muted_foreground)
                                    .child(format!("{}条", session.count)),
                            )
                        }),
                );
        }

        let Some(node) = this.explorer_node(&id) else {
            return ListItem::new(id);
        };
        let is_folder = matches!(node, workspace::Node::Folder { .. });
        let name = match node {
            workspace::Node::Folder { name, .. } | workspace::Node::Board { name, .. } => name,
        };
        let sessions = if is_folder {
            Vec::new()
        } else {
            this.explorer_board_sessions(&id, cx)
        };
        let has_sessions = !sessions.is_empty();
        let expanded = this.explorer_expanded.contains(id.as_ref());
        let renaming = this.renaming.as_ref().is_some_and(|r| r.rel == id.as_ref());
        let hovered = !renaming && this.explorer_hover.as_deref() == Some(id.as_ref());
        let is_active = !is_folder && this.active_board_key().as_deref() == Some(id.as_ref());
        let icon_color = if is_active {
            theme.primary
        } else {
            theme.muted_foreground
        };
        let rel = id.to_string();
        // The icon is the row's state, with no chevron in front of it: a
        // closed or open folder; a blank page until its conversations show,
        // then a page with its lines showing.
        let icon = if is_folder {
            folder_icon(expanded, icon_color)
        } else {
            board_icon(expanded, icon_color)
        };
        let row = ListItem::new(id)
            .h_7()
            .py_0()
            .px_0()
            .pl(px(6.0 + 14.0 * depth))
            .pr_1()
            .rounded_md()
            .text_sm();

        // Edit mode: the label becomes the inline input, and the row takes
        // no clicks until commit.
        if renaming {
            return row
                .bg(theme.popover)
                .on_click(|_, _, cx| cx.stop_propagation())
                .child(
                    h_flex().w_full().items_center().gap_1().child(icon).child(
                        div().flex_1().min_w_0().h_6().child(
                            Input::new(&this.explorer_rename_input)
                                .appearance(false)
                                .small(),
                        ),
                    ),
                );
        }

        let row = row
            .text_color(if is_active {
                theme.primary
            } else {
                theme.foreground
            })
            .on_hover({
                let view = view.clone();
                let rel = rel.clone();
                move |hovered: &bool, _, cx| {
                    view.update(cx, |this, cx| this.set_explorer_hover(*hovered, &rel, cx))
                }
            })
            .on_click({
                let view = view.clone();
                let rel = rel.clone();
                move |event, window, cx| {
                    cx.stop_propagation();
                    view.update(cx, |this, cx| {
                        this.explorer_row_clicked(
                            rel.clone(),
                            is_folder,
                            has_sessions,
                            event,
                            window,
                            cx,
                        )
                    });
                }
            })
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap_1()
                    .child(icon)
                    .child(div().flex_1().min_w_0().truncate().child(name.clone()))
                    // The count stays on a folded board, which would
                    // otherwise look — and on a single click, behave — like a
                    // board with nothing to show.
                    .when(has_sessions, |row| {
                        row.child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(format!("{}个对话", sessions.len())),
                        )
                    }),
            );

        // Row actions show only while the pointer is on the row.
        if !hovered {
            return row;
        }
        let (view, rel) = (view.clone(), rel.clone());
        row.suffix(move |_, _| explorer_row_actions(&view, &rel, is_folder))
    }

    // ------------------------------------------------------------------
    // zoom actions

    /// Set the canvas surface color (None = default white board). Used by the
    /// zoom-bar swatches and the AI's `set_canvas_background` tool. Board
    /// state (like show_grid): persisted in the scene file, not in undo
    /// history.
    pub fn set_canvas_background(&mut self, color: Option<u32>, cx: &mut Context<Self>) {
        self.canvas_background = color;
        self.mark_dirty();
        cx.notify();
    }

    /// Apply a named surface preset: background color + matching paper
    /// texture (黑板 = 墨绿底 + 粉笔灰，牛皮 = 牛皮纸底色 + 纤维…).
    /// Background and texture stay independently settable via the swatches.
    fn apply_surface(
        &mut self,
        texture: Option<PaperTexture>,
        bg: Option<u32>,
        cx: &mut Context<Self>,
    ) {
        self.set_canvas_background(bg, cx);
        self.set_canvas_texture(texture, cx);
    }

    /// Set the paper-grain material (None = plain surface).
    pub fn set_canvas_texture(&mut self, texture: Option<PaperTexture>, cx: &mut Context<Self>) {
        if self.canvas_texture == texture {
            return;
        }
        self.canvas_texture = texture;
        self.mark_dirty();
        let label = match texture {
            Some(PaperTexture::Grain) => "水彩纸",
            Some(PaperTexture::Kraft) => "牛皮纸",
            Some(PaperTexture::Chalkboard) => "黑板",
            None => "白板",
        };
        self.set_notice(format!("画布材质：{label}"), cx);
    }

    /// Cycle 白板 → 水彩纸 → 牛皮纸 → 黑板 → 白板 (zoom-bar button).
    // ------------------------------------------------------------------
    // slide pages: flip / present / add

    /// The page the camera is currently looking at (whose rect contains the
    /// viewport center), if the board has pages.
    fn current_page_index(&self) -> Option<usize> {
        if self.scene.pages.is_empty() {
            return None;
        }
        let c = self.viewport_center_world();
        crate::scene::pages::page_at(&self.scene.pages, c.x, c.y)
    }

    /// Camera-fit exactly to a page's rect (no margin) — instant, for
    /// hard-cut page effects.
    fn fit_to_page(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(p) = self.scene.pages.get(index) else {
            return;
        };
        let vp = self.viewport_bounds(cx);
        self.camera.zoom_to_rect_exact(p.bounds(), vp.size);
        self.auto_fit = false;
        self.page_fit = Some((
            self.camera,
            (vp.size.width.to_f64(), vp.size.height.to_f64()),
        ));
        cx.notify();
    }

    /// The exact-fit camera for a page (presentation framing).
    fn page_exact_camera(&self, index: usize, cx: &mut Context<Self>) -> Option<Camera> {
        let p = self.scene.pages.get(index)?;
        let vp = self.viewport_bounds(cx);
        let mut cam = self.camera;
        cam.zoom_to_rect_exact(p.bounds(), vp.size);
        Some(cam)
    }

    /// Glide the camera to `to` over `dur_ms` (smoothstep). A 16ms tick task
    /// keeps frames coming; render advances the interpolation.
    fn animate_camera_to(&mut self, to: Camera, dur_ms: u64, cx: &mut Context<Self>) {
        // A glide to a page is the user navigating: 适配 stops following.
        self.auto_fit = false;
        if self.camera == to {
            return;
        }
        self.page_anim = Some(PageAnim {
            from: self.camera,
            to,
            started: std::time::Instant::now(),
            dur_ms,
        });
        cx.notify();
        cx.spawn(async move |this, cx| loop {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(16))
                .await;
            let mut running = false;
            this.update(cx, |this, cx| {
                if let Some(anim) = &this.page_anim {
                    running = anim.started.elapsed().as_millis() < anim.dur_ms as u128 + 2;
                    cx.notify();
                }
            })
            .ok();
            if !running {
                break;
            }
        })
        .detach();
    }

    /// Flip to a page by index (clamped). Enters presentation mode if
    /// presenting, otherwise just moves the camera — always as a camera
    /// glide: pages sit side by side, so flipping reads as a lateral sweep.
    fn goto_page(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.scene.pages.is_empty() {
            return;
        }
        let i = index.min(self.scene.pages.len() - 1);
        let presenting = self.presenting.is_some();
        if presenting {
            self.presenting = Some(i);
            // The page being entered owns its transition.
            let effect = self
                .scene
                .pages
                .get(i)
                .map(|p| p.effect)
                .unwrap_or_default();
            match effect {
                crate::scene::pages::PageEffect::Fade => {
                    self.enter_fade_page(i, cx);
                    return;
                }
                crate::scene::pages::PageEffect::None => {
                    self.fit_to_page(i, cx);
                    return;
                }
                crate::scene::pages::PageEffect::Slide => {}
            }
        }
        match self.page_exact_camera(i, cx) {
            Some(mut to) => {
                if !presenting {
                    // Editing flips fit the page as 适配 does, and arm the
                    // resize-follow state at the glide's endpoint.
                    let vp = self.viewport_bounds(cx);
                    fit_into_clear_area(&mut to, self.scene.pages[i].bounds(), vp);
                    self.page_fit = Some((to, (vp.size.width.to_f64(), vp.size.height.to_f64())));
                }
                self.animate_camera_to(to, 300, cx);
            }
            None => {}
        }
    }

    /// Fade-through-black into page `i`: cut the camera immediately (the
    /// veil covers it), then ramp the veil in/hold/out via a 16ms tick.
    fn enter_fade_page(&mut self, index: usize, cx: &mut Context<Self>) {
        self.page_anim = None;
        self.fit_to_page(index, cx);
        self.last_present_fit = None;
        self.fade_veil = Some(FadeVeil {
            started: std::time::Instant::now(),
            in_ms: 140,
            hold_ms: 80,
            out_ms: 260,
        });
        cx.notify();
        let dur = std::time::Duration::from_millis(140 + 80 + 260 + 20);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(dur).await;
            this.update(cx, |this, cx| {
                this.fade_veil = None;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn goto_prev_page(&mut self, cx: &mut Context<Self>) {
        let cur = self.current_page_index().unwrap_or(0);
        self.goto_page(cur.saturating_sub(1), cx);
    }

    fn goto_next_page(&mut self, cx: &mut Context<Self>) {
        let cur = self.current_page_index().unwrap_or(0);
        self.goto_page(cur + 1, cx);
    }

    /// Enter presentation mode from the current page (or page 1) and take the
    /// window true-fullscreen — like PowerPoint's show mode, no title bar,
    /// no taskbar. Returns whether presenting actually started. The exact
    /// camera fit happens in render: the fullscreen toggle lands a frame
    /// after this call, and the viewport size must be final before fitting.
    fn start_presenting(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.scene.pages.is_empty() {
            self.set_notice("画布上还没有幻灯片页面", cx);
            return false;
        }
        let start = self.current_page_index().unwrap_or(0);
        self.presenting = Some(start);
        self.auto_fit = false;
        // Chrome starts visible; the idle watcher below hides it.
        self.present_chrome_visible = true;
        self.present_last_move = Some(std::time::Instant::now());
        // Presentation hides all chrome, settings included; drop the overlay
        // so exiting the show doesn't resurrect it.
        self.settings_open = false;
        self.last_present_fit = None;
        self.present_debut = true;
        self.last_seen_viewport = None;
        self.present_resize_at = None;
        if !window.is_fullscreen() {
            window.toggle_fullscreen();
        }
        // Auto-hide watcher: while presenting, fade the page controls out
        // after a short pointer idle; any move re-shows them
        // (bump_present_chrome). Exits the loop when the show ends.
        cx.spawn(async move |this, cx| loop {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(400))
                .await;
            let keep = this.update(cx, |this, cx| {
                if this.presenting.is_none() {
                    return false;
                }
                let idle = this.present_last_move.map_or(true, |t| {
                    t.elapsed() >= std::time::Duration::from_millis(2500)
                });
                if idle && this.present_chrome_visible {
                    this.present_chrome_visible = false;
                    cx.notify();
                } else if !idle && !this.present_chrome_visible {
                    this.present_chrome_visible = true;
                    cx.notify();
                }
                true
            });
            if !matches!(keep, Ok(true)) {
                break;
            }
        })
        .detach();
        // Lift the veil on a timer, NOT on a render frame: once the black
        // veil is up nothing else repaints, so a render-driven reveal waits
        // for a stray input (~2s felt delay). 300ms is enough for the
        // fullscreen toggle to land and the viewport bounds to settle; the
        // render-side drift refit stays as a backstop for later resizes.
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(300))
                .await;
            this.update(cx, |this, cx| {
                if this.presenting.is_some() && this.present_debut {
                    this.present_debut = false;
                    if let Some(i) = this.presenting {
                        // The first page's effect is the show opener.
                        let effect = this
                            .scene
                            .pages
                            .get(i)
                            .map(|p| p.effect)
                            .unwrap_or_default();
                        match effect {
                            crate::scene::pages::PageEffect::Slide => {
                                if let Some(to) = this.page_exact_camera(i, cx) {
                                    this.animate_camera_to(to, 450, cx);
                                }
                            }
                            crate::scene::pages::PageEffect::None => {
                                this.fit_to_page(i, cx);
                            }
                            crate::scene::pages::PageEffect::Fade => {
                                // Cut to the page behind the (opaque) veil,
                                // then let the veil ramp out in its place.
                                this.fit_to_page(i, cx);
                                this.fade_veil = Some(FadeVeil {
                                    started: std::time::Instant::now(),
                                    in_ms: 0,
                                    hold_ms: 0,
                                    out_ms: 420,
                                });
                                let dur = std::time::Duration::from_millis(440);
                                cx.spawn(async move |this, cx| {
                                    cx.background_executor().timer(dur).await;
                                    this.update(cx, |this, cx| {
                                        this.fade_veil = None;
                                        cx.notify();
                                    })
                                    .ok();
                                })
                                .detach();
                            }
                        }
                    }
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
        true
    }

    /// Leave presentation mode; keep the camera on the last page (the fit
    /// with the regular editing margin happens in render, once the windowed
    /// viewport is back) and restore the windowed geometry if the show took
    /// the window fullscreen.
    fn exit_presenting(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let last = self.presenting.take();
        self.last_present_fit = None;
        self.present_debut = false;
        if let Some(i) = last {
            // Re-fit with the editing margin in render, after the windowed
            // bounds are back (the current viewport is still fullscreen here).
            self.pending_page_focus = Some(i);
        }
        if window.is_fullscreen() {
            window.toggle_fullscreen();
        }
        cx.notify();
    }

    /// Delete the page the camera is looking at. Only the page frame is
    /// removed — its elements stay on the canvas (a mistaken delete costs
    /// nothing), which the notice says out loud.
    fn delete_current_page(&mut self, cx: &mut Context<Self>) {
        let Some(i) = self.current_page_index() else {
            self.set_notice("视图中心不在任何页面内，无法确定要删除哪页", cx);
            return;
        };
        let title = self.scene.pages[i].title.clone();
        self.scene.pages.remove(i);
        // Keep the presenting index valid (page flip clamps on next use).
        if let Some(p) = self.presenting {
            self.presenting = Some(if i < p {
                p - 1
            } else {
                p.min(self.scene.pages.len().saturating_sub(1))
            });
        }
        self.mark_dirty();
        self.set_notice(format!("已删除页面「{title}」（页内元素保留在画布上）"), cx);
        cx.notify();
    }

    /// Manually add a page (page-bar button). The AI creates pages via the
    /// `add_page` tool with an explicit ratio; a manual page extends the
    /// current deck in its existing ratio (a stray 16:9 page in the middle
    /// of a 9:16 deck both looks broken and trips the ratio rubric), or
    /// defaults to 16:9 when the board has no pages yet.
    fn add_page_manual(&mut self, cx: &mut Context<Self>) {
        let ratio = self
            .scene
            .pages
            .last()
            .map(|p| PageRatio::from_size(p.w, p.h))
            .unwrap_or_default();
        let (rect, title, number) = {
            let (page, number) = crate::scene::pages::push_page(
                &mut self.scene.pages,
                None,
                ratio,
                crate::scene::pages::PageEffect::Slide,
            );
            (page.bounds(), page.title.clone(), number)
        };
        self.mark_dirty();
        let vp = self.viewport_bounds(cx);
        fit_into_clear_area(&mut self.camera, rect, vp);
        self.auto_fit = false;
        self.set_notice(
            format!("已添加第 {number} 页「{title}」（{}）", ratio.label()),
            cx,
        );
        cx.notify();
    }

    fn zoom_by(&mut self, factor: f64, cx: &mut Context<Self>) {
        self.auto_fit = false;
        let vp = self.viewport_bounds(cx);
        let center = point(
            vp.origin.x + vp.size.width * 0.5,
            vp.origin.y + vp.size.height * 0.5,
        );
        self.camera.zoom_at(factor, center, self.canvas_origin());
        cx.notify();
    }

    fn zoom_reset(&mut self, cx: &mut Context<Self>) {
        self.auto_fit = false;
        let vp = self.viewport_bounds(cx);
        let center = point(
            vp.origin.x + vp.size.width * 0.5,
            vp.origin.y + vp.size.height * 0.5,
        );
        let factor = 1.0 / self.camera.zoom;
        self.camera.zoom_at(factor, center, self.canvas_origin());
        cx.notify();
    }

    /// Fit `bounds` into the visible area and keep fitting it while the
    /// visible area changes — until the user pans or zooms (see
    /// `follow_visible_area`). What gets fitted is [`Self::fit_bounds`]: the
    /// page in view on a board with pages, everything drawn otherwise.
    fn fit_content(&mut self, cx: &mut Context<Self>) {
        let vp = self.viewport_bounds(cx);
        match self.fit_bounds() {
            Some(bounds) => fit_into_clear_area(&mut self.camera, bounds, vp),
            // Nothing on the board yet: the view a new board opens with, the
            // origin at the canvas's corner at 100%. A dead button read as
            // 适配 not working.
            None => self.camera = Camera::default(),
        }
        self.auto_fit = true;
        self.auto_fit_rect = Some(visible_rect(vp));
    }

    /// What 适配 fits. A deck is read a page at a time: fitting every page at
    /// once shrinks them to a row of thumbnails — eight pages came to 14%.
    /// So with pages on the board it is the page in view, or when the view is
    /// centred between pages the nearest of them.
    fn fit_bounds(&self) -> Option<WBounds> {
        if !self.scene.pages.is_empty() {
            let c = self.viewport_center_world();
            return crate::scene::pages::nearest_page(&self.scene.pages, c.x, c.y)
                .and_then(|i| self.scene.pages.get(i))
                .map(crate::scene::pages::Page::bounds);
        }
        self.scene.content_bounds()
    }

    /// Fit again after the visible area changed, while 适配 is still in
    /// charge. The visible area is measured from the canvas's bounds, which
    /// only its prepaint knows — so this runs from there, once they are up to
    /// date.
    fn follow_visible_area(&mut self, cx: &mut Context<Self>) {
        if !self.auto_fit || self.presenting.is_some() {
            return;
        }
        let vp = self.viewport_bounds(cx);
        let rect = visible_rect(vp);
        if self.auto_fit_rect == Some(rect) {
            return;
        }
        if let Some(bounds) = self.fit_bounds() {
            fit_into_clear_area(&mut self.camera, bounds, vp);
        }
        self.auto_fit_rect = Some(rect);
        cx.notify();
    }

    // ------------------------------------------------------------------
    // mouse handlers

    fn on_left_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        e2e_debug(&format!(
            "left_down pos=({:.0},{:.0}) tool={:?} click_count={}",
            event.position.x, event.position.y, self.tool, event.click_count
        ));
        // Presentation mode is view-only: no drawing, selecting or panning.
        // Flipping is keyboard-driven (PageUp/PageDown/arrows), Esc exits.
        if self.presenting.is_some() {
            return;
        }
        // The settings page covers the whole content area: clicks belong to
        // its fields/buttons, never to the canvas beneath.
        if self.settings_open {
            return;
        }
        // Windows: the in-app title bar spans the top MENU_BAR_HEIGHT px.
        // Clicks there belong to it (menu bar / drag area / caption buttons),
        // not the canvas, so don't start a canvas action. The caption buttons
        // stop propagation themselves, but the drag surface cannot - HTCAPTION
        // needs the NC mouse-down to reach DefWindowProcW so the window moves -
        // so guard here instead.
        if cfg!(target_os = "windows") && event.position.y < px(MENU_BAR_HEIGHT) {
            return;
        }
        // A left click closes any open context menu. The menu dismisses
        // itself on the same click; this keeps a click that reached the
        // canvas from leaving it drawn.
        if self.context_menu.is_some() {
            self.context_menu = None;
            self.context_menu_view = None;
            cx.notify();
        }
        // Ignore clicks that land on the AI panel - the panel owns those (its
        // input field, selectable text, buttons). Returning before the focus
        // grab below keeps the panel's widgets focused and interactive.
        if self.over_ai_panel(event.position, window, cx) {
            return;
        }
        // Same for the left explorer panel (workspace tree).
        if self.over_explorer(event.position) {
            return;
        }
        self.focus_handle.focus(window, cx);
        let world = self.to_world(event.position);

        // While editing: clicks inside the text move the caret; outside commits.
        if let Some(ed_id) = self.editing.as_ref().map(|e| e.element_id) {
            if let Some(el) = self.scene.get(ed_id) {
                if el.bounds.inflate(8.0, 8.0).contains(world) {
                    if let Some(char_off) = self.char_index_for_screen(event.position, window) {
                        if let Some(ed) = self.editing.as_mut() {
                            ed.session.set_caret(char_off, event.modifiers.shift);
                        }
                        cx.notify();
                    }
                    return;
                }
            }
            // Committing on outside-click: if a brand-new text element was
            // just created, switch to Select and select it (Excalidraw style).
            // A bound label selects its container instead — labels aren't
            // independently selectable.
            if let Some(new_id) = self.commit_editing(window, cx) {
                self.tool = ActiveTool::Select;
                let target = self
                    .scene
                    .get(new_id)
                    .and_then(|e| e.container_id())
                    .unwrap_or(new_id);
                self.selection = vec![target];
                cx.notify();
                return;
            }
        }

        // Modifier + left-drag gestures work from ANY tool (except while editing
        // text, where the keystrokes belong to the input field). The active tool
        // is never changed, so releasing the mouse returns to it.
        let ctrl = event.modifiers.control || event.modifiers.platform;
        let shift = event.modifiers.shift;
        if self.editing.is_none() {
            if shift && self.tool != ActiveTool::Pen {
                // Shift + left-drag: temporary freehand stroke (Excalidraw's
                // "hold to sketch"). Reuses the Pen tool's drag path — over a
                // raster canvas the stroke rasterizes into it.
                self.temp_pen = true;
                self.drag = match self.canvas_at(world) {
                    Some(id) => self.begin_canvas_draw(id, world),
                    None => self.begin_freedraw(world),
                };
                cx.notify();
                return;
            } else if ctrl && self.tool != ActiveTool::Hand {
                // Ctrl + left-drag: temporarily pan the canvas (like the Hand
                // tool) without leaving the current tool.
                self.temp_pan = true;
                self.drag = DragState::Panning {
                    last_screen: event.position,
                };
                cx.notify();
                return;
            }
        }

        match self.tool {
            ActiveTool::Hand => {
                self.drag = DragState::Panning {
                    last_screen: event.position,
                };
            }
            ActiveTool::Select => self.select_down(event, world, cx),
            ActiveTool::Rectangle | ActiveTool::Diamond | ActiveTool::Ellipse => {
                self.drag = DragState::Drawing {
                    start: world,
                    seed: crate::scene::new_seed(),
                };
            }
            ActiveTool::Arrow | ActiveTool::Line => {
                self.drag = DragState::Drawing {
                    start: world,
                    seed: crate::scene::new_seed(),
                };
            }
            ActiveTool::Pen => {
                // Stylus eraser tip: Windows Ink routes the flipped pen
                // through the pen tool with the eraser flag set — erase
                // instead of drawing.
                if crate::platform::latest_pen_sample().is_some_and(|s| s.eraser) {
                    self.begin_erase(world, cx);
                } else {
                    // Pen-down inside a raster canvas rasterizes into it
                    // (watercolor/dry-brush live preview); elsewhere it is an
                    // ordinary board-level freedraw stroke.
                    self.drag = match self.canvas_at(world) {
                        Some(id) => self.begin_canvas_draw(id, world),
                        None => self.begin_freedraw(world),
                    };
                }
            }
            ActiveTool::Text => {
                let hit = self.scene.hit_test(world, self.hit_tolerance());
                let is_text = hit.is_some_and(|id| self.scene.get(id).is_some_and(|e| e.is_text()));
                let is_container =
                    hit.is_some_and(|id| self.scene.get(id).is_some_and(|e| e.is_container()));
                if let Some(id) = hit.filter(|_| is_text) {
                    self.start_editing(id, false, cx);
                } else if let Some(id) = hit.filter(|_| is_container) {
                    // Text tool on a shape edits its label (Excalidraw).
                    self.edit_container_label(id, cx);
                } else {
                    // Drag to size the text box first; release to edit.
                    self.drag = DragState::Drawing {
                        start: world,
                        seed: crate::scene::new_seed(),
                    };
                }
            }
            ActiveTool::Eraser => {
                self.begin_erase(world, cx);
            }
        }
        cx.notify();
    }

    /// Start an erase drag at `world`: removes the hit element (if any) and
    /// enters the continuous-erase drag state. Shared by the Eraser tool and
    /// the stylus-eraser tip (Windows Ink routes the flipped pen through the
    /// Pen tool with the eraser flag set).
    fn begin_erase(&mut self, world: WPoint, cx: &mut Context<Self>) {
        let mut removed = false;
        if let Some(id) = self.scene.hit_test(world, self.hit_tolerance()) {
            self.history.record(&self.scene);
            self.remove_element(id);
            self.selection.retain(|s| *s != id);
            removed = true;
            self.mark_dirty();
        }
        self.drag = DragState::Erasing {
            removed_any: removed,
        };
        cx.notify();
    }

    fn select_down(&mut self, event: &MouseDownEvent, world: WPoint, cx: &mut Context<Self>) {
        // 0. vertex/midpoint control handles of a single selected line/arrow
        // (screen-space hit test, ahead of the bbox resize handles they may
        // overlap).
        if let Some((id, handles)) = self.selected_line_point_handles() {
            for (target, rect) in handles {
                if rect.contains(&event.position) {
                    let original = self.scene.get(id).cloned();
                    if let Some(original) = original {
                        self.drag = DragState::EditingPoint {
                            element: id,
                            original,
                            target,
                            recorded: false,
                        };
                        cx.notify();
                        return;
                    }
                }
            }
        }

        // 1. resize handles (screen-space hit test).
        if !self.selection.is_empty() {
            if let Some(bounds) = self.selection_bounds_world() {
                let screen_bounds = self.world_bounds_to_screen(bounds);
                for (handle, rect) in handle_rects(screen_bounds) {
                    if rect.contains(&event.position) {
                        let originals: Vec<Element> = self
                            .selection
                            .iter()
                            .filter_map(|id| self.scene.get(*id).cloned())
                            .collect();
                        self.drag = DragState::Resizing {
                            handle,
                            original_bounds: bounds,
                            originals,
                            recorded: false,
                        };
                        return;
                    }
                }
            }
        }

        // 1b. Drag-to-move the existing selection from anywhere inside its
        // bbox (not just on the stroke). This matters for point elements
        // (lines/arrows) whose hit_test only matches the thin stroke: a
        // click inside the bbox but off the line would otherwise start a
        // marquee and clear the selection. Excalidraw also lets you grab
        // anywhere inside the selection box to move it.
        if !self.selection.is_empty()
            && !event.modifiers.shift
            && self.selection_bounds_world().is_some_and(|b| {
                b.inflate(self.hit_tolerance(), self.hit_tolerance())
                    .contains(world)
            })
        {
            self.drag = DragState::Moving {
                last_world: world,
                recorded: false,
            };
            cx.notify();
            return;
        }

        // 2. element hit test.
        let hit = self.scene.hit_test(world, self.hit_tolerance());
        // Remember when the raw hit is a bound label: a single click on the
        // label of an *already-selected* container edits it (Excalidraw).
        let label_hit = hit.and_then(|id| {
            let e = self.scene.get(id)?;
            let cid = e.container_id()?;
            Some((id, cid))
        });
        // Clicks on a bound label act on its container: labels aren't
        // independently selectable with the Select tool (Excalidraw);
        // double-clicking the container edits the label.
        let hit = hit.map(|id| {
            self.scene
                .get(id)
                .and_then(|e| e.container_id())
                .unwrap_or(id)
        });
        if let Some(id) = hit {
            if event.click_count == 1 && !event.modifiers.shift {
                if let Some((label_id, cid)) = label_hit {
                    if cid == id && self.selection.contains(&cid) {
                        self.selection = vec![label_id];
                        self.start_editing(label_id, false, cx);
                        return;
                    }
                }
            }
            let already = self.selection.contains(&id);
            if event.modifiers.shift {
                if already {
                    self.selection.retain(|s| *s != id);
                } else {
                    self.selection.push(id);
                }
            } else if !already {
                self.selection = vec![id];
            }
            // Double-click on a text element starts editing; on a shape it
            // edits the shape's bound label (creating one if needed).
            if event.click_count == 2 && !event.modifiers.shift {
                if self.scene.get(id).is_some_and(|e| e.is_text()) {
                    self.start_editing(id, false, cx);
                    return;
                }
                if self.scene.get(id).is_some_and(|e| e.is_container()) {
                    self.edit_container_label(id, cx);
                    return;
                }
            }
            self.drag = DragState::Moving {
                last_world: world,
                recorded: false,
            };
        } else {
            // 3. empty canvas: marquee (or clear selection).
            let base = if event.modifiers.shift {
                self.selection.clone()
            } else {
                Vec::new()
            };
            if !event.modifiers.shift {
                self.selection.clear();
            }
            self.drag = DragState::Marquee {
                start: world,
                current: world,
                base_selection: base,
            };
        }
        cx.notify();
    }

    /// Right-click: open a context menu (layer ops / delete / delete-vertex).
    /// Right-clicking an element selects it first (Excalidraw behavior);
    /// right-clicking a vertex handle of a selected line/arrow adds a
    /// "delete vertex" item. Right-clicking empty canvas with no selection
    /// opens nothing.
    fn on_right_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settings_open {
            return;
        }
        if self.over_ai_panel(event.position, window, cx) {
            return;
        }
        if self.over_explorer(event.position) {
            return;
        }
        let world = self.to_world(event.position);

        // Vertex handle hit on a single selected line/arrow: open the menu
        // with a "delete vertex" item, without changing the selection.
        if let Some((id, handles)) = self.selected_line_point_handles() {
            for (target, rect) in &handles {
                if let PointTarget::Vertex(index) = target {
                    if rect.contains(&event.position) {
                        let can_delete = self
                            .scene
                            .get(id)
                            .map(|el| el.absolute_points().len() > 2)
                            .unwrap_or(false);
                        if can_delete {
                            self.open_context_menu(event.position, Some(*index), window, cx);
                        }
                        return;
                    }
                }
            }
        }

        // Otherwise: right-click selects the element under the cursor (if any
        // and not already selected, no shift), then opens the menu if there
        // is a selection.
        if let Some(id) = self.scene.hit_test(world, self.hit_tolerance()) {
            // Resolve bound labels to their container (labels aren't
            // independently selectable).
            let id = self
                .scene
                .get(id)
                .and_then(|e| e.container_id())
                .unwrap_or(id);
            if !event.modifiers.shift && !self.selection.contains(&id) {
                self.selection = vec![id];
            }
        }
        if !self.selection.is_empty() {
            self.open_context_menu(event.position, None, window, cx);
        }
    }

    /// Open the right-click menu at `position`: the kit's `PopupMenu`, drawn
    /// by `render_context_menu` until it dismisses itself — an item picked,
    /// Esc, a click outside — and the board forgets it.
    fn open_context_menu(
        &mut self,
        position: Point<Pixels>,
        vertex: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let weak = cx.weak_entity();
        let ids = self.selection.clone();
        // Layer ops are greyed out while the move can't apply.
        let enabled = [
            self.scene.can_front(&ids),
            self.scene.can_forward(&ids),
            self.scene.can_backward(&ids),
            self.scene.can_back(&ids),
        ];
        // Shortcut badges are read from the binding of each item's action,
        // and the focus comes back here when the menu closes.
        let focus = self.focus_handle.clone();
        let menu = PopupMenu::build(window, cx, move |menu, _, _| {
            let reorder = |op: LayerOp| {
                let weak = weak.clone();
                move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                    weak.update(cx, |board, cx| board.reorder_layers(op, cx))
                        .ok();
                }
            };
            let mut menu = menu.action_context(focus.clone()).min_w(px(190.0));
            // Contextual: delete the vertex under the cursor (selected
            // line/arrow).
            if let Some(index) = vertex {
                let weak = weak.clone();
                menu = menu
                    .item(PopupMenuItem::new("删除顶点").on_click(move |_, _, cx| {
                        weak.update(cx, |board, cx| board.delete_vertex(index, cx))
                            .ok();
                    }))
                    .item(PopupMenuItem::separator());
            }
            for ((op, label, icon), enabled) in [
                (LayerOp::ToFront, "置于顶层", IconName::ArrowUp),
                (LayerOp::Forward, "上移一层", IconName::ChevronUp),
                (LayerOp::Backward, "下移一层", IconName::ChevronDown),
                (LayerOp::ToBack, "置于底层", IconName::ArrowDown),
            ]
            .into_iter()
            .zip(enabled)
            {
                // The action is only what the shortcut badge is read from:
                // the click runs the op directly, as the toolbar does.
                let action: Box<dyn gpui::Action> = match op {
                    LayerOp::ToFront => Box::new(BringToFront),
                    LayerOp::Forward => Box::new(BringForward),
                    LayerOp::Backward => Box::new(SendBackward),
                    LayerOp::ToBack => Box::new(SendToBack),
                };
                menu = menu.item(
                    PopupMenuItem::new(label)
                        .icon(Icon::new(icon))
                        .action(action)
                        .disabled(!enabled)
                        .on_click(reorder(op)),
                );
            }
            let weak_delete = weak.clone();
            menu.item(PopupMenuItem::separator()).item(
                PopupMenuItem::new("删除")
                    .icon(Icon::new(IconName::Delete))
                    .action(Box::new(DeleteSelection))
                    .disabled(ids.is_empty())
                    .on_click(move |_, _, cx| {
                        weak_delete
                            .update(cx, |board, cx| board.delete_selection(cx))
                            .ok();
                    }),
            )
        });
        cx.subscribe(&menu, |this, menu, _: &DismissEvent, cx| {
            // A right-click elsewhere opens the next menu before this one's
            // dismissal is delivered: only forget the menu that dismissed.
            if this.context_menu_view.as_ref() == Some(&menu) {
                this.context_menu = None;
                this.context_menu_view = None;
                cx.notify();
            }
        })
        .detach();
        // The menu takes the keyboard (arrows, Enter, Esc) while it is open.
        menu.focus_handle(cx).focus(window, cx);
        self.context_menu = Some(ContextMenuState { position, vertex });
        self.context_menu_view = Some(menu);
        cx.notify();
    }

    fn on_middle_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settings_open {
            return;
        }
        if self.over_ai_panel(event.position, window, cx) {
            return;
        }
        if self.over_explorer(event.position) {
            return;
        }
        self.drag = DragState::Panning {
            last_screen: event.position,
        };
        cx.notify();
    }

    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The settings page owns hover/cursor on the whole content area while
        // it's open; the canvas must not react to moves beneath it.
        if self.settings_open {
            return;
        }
        // Ignore moves over the AI panel — the panel owns hover/cursor/selection
        // there, and the canvas must not fight it (e.g. update the hover handle
        // or keep an in-progress drag updating while the pointer is over text).
        if self.over_ai_panel(event.position, window, cx) {
            return;
        }
        // The explorer panel owns hover there too.
        if self.over_explorer(event.position) {
            return;
        }
        // Track modifier state so render() can hint the pending gesture cursor
        // (Ctrl => pan hand, Shift => pen crosshair) while hovering, before any
        // button is pressed.
        let modifiers_changed = self.modifiers != event.modifiers;
        self.modifiers = event.modifiers;
        let world = self.to_world(event.position);
        // Take the drag state out to avoid borrowing conflicts while
        // mutating the scene/history.
        let drag = std::mem::take(&mut self.drag);
        match drag {
            DragState::Idle => {
                // Hover detection: which element/handle is under the cursor?
                // Used by render() to pick a move/resize cursor that hints the
                // available action. Control-point handles of a single selected
                // line/arrow win over the bbox resize handles where they
                // overlap.
                let new_point = if self.tool == ActiveTool::Select {
                    self.selected_line_point_handles().and_then(|(_, handles)| {
                        handles
                            .into_iter()
                            .find(|(_, rect)| rect.contains(&event.position))
                            .map(|(t, _)| t)
                    })
                } else {
                    None
                };
                let new_handle = if new_point.is_none()
                    && !self.selection.is_empty()
                    && self.tool == ActiveTool::Select
                {
                    if let Some(bounds) = self.selection_bounds_world() {
                        let screen_bounds = self.world_bounds_to_screen(bounds);
                        crate::render::handle_rects(screen_bounds)
                            .into_iter()
                            .find(|(_, rect)| rect.contains(&event.position))
                            .map(|(h, _)| h)
                    } else {
                        None
                    }
                } else {
                    None
                };
                let new_over_element = new_handle.is_none()
                    && new_point.is_none()
                    && self.tool == ActiveTool::Select
                    && (self
                        .scene
                        .hit_test(world, self.hit_tolerance())
                        .is_some()
                        // Also treat the inside of the selection bbox as
                        // "over an element" so the move cursor shows even
                        // where a thin line's hit_test misses (the bbox is
                        // the draggable area per select_down's 1b step).
                        || (!self.selection.is_empty()
                            && self
                                .selection_bounds_world()
                                .is_some_and(|b| {
                                    b.inflate(
                                        self.hit_tolerance(),
                                        self.hit_tolerance(),
                                    )
                                    .contains(world)
                                })));
                if new_over_element != self.hover_over_element
                    || new_handle != self.hover_handle
                    || new_point != self.hover_point
                    || modifiers_changed
                {
                    self.hover_over_element = new_over_element;
                    self.hover_handle = new_handle;
                    self.hover_point = new_point;
                    cx.notify();
                }
                self.drag = DragState::Idle;
            }
            DragState::Panning { mut last_screen } => {
                let dx = event.position.x - last_screen.x;
                let dy = event.position.y - last_screen.y;
                self.auto_fit = false;
                self.camera.pan_by_screen(dx, dy);
                last_screen = event.position;
                self.drag = DragState::Panning { last_screen };
                cx.notify();
            }
            DragState::Drawing { start, seed } => {
                self.update_draft(start, world, event.modifiers.shift, seed);
                self.drag = DragState::Drawing { start, seed };
                e2e_debug(&format!(
                    "move_drawing pos=({:.0},{:.0}) world=({:.0},{:.0})",
                    event.position.x, event.position.y, world.x, world.y
                ));
                cx.notify();
            }
            DragState::Freedraw {
                mut collector,
                seed,
            } => {
                // The collector applies decimation (2-screen-px rule), EMA
                // smoothing, and pressure (hardware stylus pressure from the
                // WM_POINTER hook when a pen is live, velocity-simulated
                // otherwise); notify only when a sample was actually captured.
                let hw = self.hw_pressure();
                if collector.push_with_pressure(world, hw) {
                    cx.notify();
                }
                // 一笔连续（割裂感修复）：画布外起笔、运笔进入画布时，
                // 同一条 collector 接续为画布笔画——抬笔时画布内段光栅、
                // 画布外段落成矢量笔迹，一笔不断成两截。
                if let Some(id) = self.canvas_at(world) {
                    self.drag = DragState::CanvasDraw {
                        element_id: id,
                        collector,
                        style: self.canvas_style_snapshot(),
                    };
                } else {
                    self.drag = DragState::Freedraw { collector, seed };
                }
            }
            DragState::CanvasDraw {
                element_id,
                mut collector,
                style,
            } => {
                // Same capture pipeline as Freedraw; the build_paint canvas
                // arm rasterizes the collector state into the surface each
                // frame, so the live preview IS the pixel result.
                let hw = self.hw_pressure();
                if collector.push_with_pressure(world, hw) {
                    cx.notify();
                }
                self.drag = DragState::CanvasDraw {
                    element_id,
                    collector,
                    style,
                };
            }
            DragState::Moving {
                mut last_world,
                mut recorded,
            } => {
                let dx = world.x - last_world.x;
                let dy = world.y - last_world.y;
                if dx != 0.0 || dy != 0.0 {
                    if !recorded {
                        self.history.record(&self.scene);
                        recorded = true;
                        self.mark_dirty();
                    }
                    for id in &self.selection {
                        if let Some(el) = self.scene.get_mut(*id) {
                            el.translate(dx, dy);
                        }
                    }
                    // Bound labels follow their containers (they are not
                    // part of the selection themselves).
                    let sel = self.selection.clone();
                    for el in &mut self.scene.elements {
                        if let Some(cid) = el.container_id() {
                            if sel.contains(&cid) && !sel.contains(&el.id) {
                                el.translate(dx, dy);
                            }
                        }
                    }
                    last_world = world;
                    cx.notify();
                }
                self.drag = DragState::Moving {
                    last_world,
                    recorded,
                };
            }
            DragState::EditingPoint {
                element,
                original,
                target,
                mut recorded,
            } => {
                // Recompute from the stable original on every move: for a
                // midpoint drag this re-inserts the new vertex at the same
                // segment each time, so the drag is idempotent.
                let mut edited = original.clone();
                match target {
                    PointTarget::Vertex(i) => edited.set_absolute_point(i, world),
                    PointTarget::Midpoint(seg) => edited.insert_absolute_point_after(seg, world),
                }
                // Gate on an actual change so a click without movement neither
                // inserts a vertex nor pollutes the undo history.
                if edited != original {
                    if !recorded {
                        self.history.record(&self.scene);
                        recorded = true;
                        self.mark_dirty();
                    }
                    if let Some(el) = self.scene.get_mut(element) {
                        *el = edited;
                    }
                    // Bound labels re-wrap/re-center on the (possibly new)
                    // container bounds.
                    self.update_container_labels(&[element]);
                    cx.notify();
                }
                self.drag = DragState::EditingPoint {
                    element,
                    original,
                    target,
                    recorded,
                };
            }
            DragState::Resizing {
                handle,
                original_bounds,
                originals,
                mut recorded,
            } => {
                let new_bounds = handle.resize_bounds(original_bounds, world);
                let (sx, sy) = if original_bounds.w > 1e-6 && original_bounds.h > 1e-6 {
                    (
                        new_bounds.w / original_bounds.w,
                        new_bounds.h / original_bounds.h,
                    )
                } else {
                    (1.0, 1.0)
                };
                if !recorded {
                    self.history.record(&self.scene);
                    recorded = true;
                    self.mark_dirty();
                }
                // The rescale pivot is the dragged handle's opposite corner
                // (the anchor kept fixed by resize_bounds). It must NOT be
                // hardcoded to the top-left: e.g. dragging the NE handle
                // anchors the SW corner, so scaling must pivot about SW.
                // Matches the anchor computation in Handle::resize_bounds.
                let (fx, fy) = handle.fraction();
                let pivot = WPoint::new(
                    original_bounds.x + original_bounds.w * (1.0 - fx),
                    original_bounds.y + original_bounds.h * (1.0 - fy),
                );
                let is_corner = matches!(
                    handle,
                    crate::render::Handle::Nw
                        | crate::render::Handle::Ne
                        | crate::render::Handle::Se
                        | crate::render::Handle::Sw
                );
                let is_horizontal_edge =
                    matches!(handle, crate::render::Handle::E | crate::render::Handle::W);
                for original in &originals {
                    let mut scaled = original.clone();
                    if let ElementKind::Text {
                        font_size,
                        wrap_width,
                        min_height,
                        ..
                    } = &mut scaled.kind
                    {
                        // Text resize is handle-aware:
                        //  - corner: scale font (and wrap width) uniformly
                        //  - horizontal edge (E/W): change wrap width, keep font
                        //  - vertical edge (N/S): change frame height (min_height),
                        //    keep font size and wrap width — text keeps its
                        //    layout; extra height is blank space below the text.
                        if is_corner {
                            let scale = (sx.abs() + sy.abs()) / 2.0;
                            *font_size = (*font_size * scale.max(0.05)).clamp(4.0, 400.0);
                            if let Some(w) = wrap_width {
                                *w = (*w * scale).max(4.0);
                            }
                            *min_height = min_height.map(|h| (h * scale).max(4.0));
                        } else if is_horizontal_edge {
                            // Enable/update wrapping at the new width.
                            *wrap_width = Some(new_bounds.w.max(8.0));
                        } else {
                            // Vertical edge (N/S): font size unchanged; width
                            // reverts to fit content (drop wrap_width) and only
                            // the frame height follows the drag.
                            *wrap_width = None;
                            *min_height = Some(new_bounds.h.max(*font_size * LINE_HEIGHT));
                        }
                        // Position the element at the new top-left; width/height
                        // will be recomputed by pending_measure.
                        scaled.bounds.x = new_bounds.x;
                        scaled.bounds.y = new_bounds.y;
                    } else {
                        scaled.rescale(sx, sy, pivot);
                    }
                    if scaled.is_text() {
                        self.pending_measure.push(original.id);
                    }
                    if let Some(el) = self.scene.get_mut(original.id) {
                        *el = scaled;
                    }
                }
                // Bound labels of resized containers re-wrap to the new
                // container width; pending_measure then re-measures and
                // re-centers them.
                let resized_ids: Vec<ElementId> = originals.iter().map(|o| o.id).collect();
                let container_bounds: Vec<(ElementId, WBounds)> = resized_ids
                    .iter()
                    .filter_map(|id| self.scene.get(*id).map(|c| (*id, c.bounds)))
                    .collect();
                for el in &mut self.scene.elements {
                    if resized_ids.contains(&el.id) {
                        continue;
                    }
                    let Some(cid) = el.container_id() else {
                        continue;
                    };
                    let Some((_, cb)) = container_bounds.iter().find(|(id, _)| *id == cid) else {
                        continue;
                    };
                    if let ElementKind::Text { wrap_width, .. } = &mut el.kind {
                        *wrap_width = Some(cb.w.max(10.0));
                        self.pending_measure.push(el.id);
                    }
                }
                self.drag = DragState::Resizing {
                    handle,
                    original_bounds,
                    originals,
                    recorded,
                };
                cx.notify();
            }
            DragState::Marquee {
                start,
                base_selection,
                ..
            } => {
                let current = world;
                let area = WBounds::from_corners(start, current);
                let mut new_selection = base_selection.clone();
                for id in self.scene.elements_in(&area) {
                    if !new_selection.contains(&id) {
                        new_selection.push(id);
                    }
                }
                self.selection = new_selection;
                self.drag = DragState::Marquee {
                    start,
                    current,
                    base_selection,
                };
                cx.notify();
            }
            DragState::Erasing { mut removed_any } => {
                if let Some(id) = self.scene.hit_test(world, self.hit_tolerance()) {
                    if !removed_any {
                        self.history.record(&self.scene);
                        removed_any = true;
                    }
                    self.remove_element(id);
                    self.selection.retain(|s| *s != id);
                    self.mark_dirty();
                    cx.notify();
                }
                self.drag = DragState::Erasing { removed_any };
            }
        }
    }

    /// Update the in-progress draft shape. The `seed` comes from the drag
    /// state and stays constant for the whole drag, so the rough jitter of
    /// the draft doesn't re-randomize every frame.
    fn update_draft(&mut self, start: WPoint, current: WPoint, constrain: bool, seed: u64) {
        let mut end = current;
        if constrain {
            // Shift: squares / circles / straight lines.
            let dx = current.x - start.x;
            let dy = current.y - start.y;
            end = if matches!(self.tool, ActiveTool::Arrow | ActiveTool::Line) {
                // snap to 15°
                let angle = dy.atan2(dx);
                let snapped = (angle / (15f64.to_radians())).round() * 15f64.to_radians();
                let len = (dx * dx + dy * dy).sqrt();
                WPoint::new(start.x + len * snapped.cos(), start.y + len * snapped.sin())
            } else {
                let side = dx.abs().max(dy.abs());
                WPoint::new(start.x + side * dx.signum(), start.y + side * dy.signum())
            };
        }
        let bounds = WBounds::from_corners(start, end);
        let kind = match self.tool {
            ActiveTool::Rectangle => Some(ElementKind::Rectangle),
            ActiveTool::Diamond => Some(ElementKind::Diamond),
            ActiveTool::Ellipse => Some(ElementKind::Ellipse),
            ActiveTool::Line => Some(ElementKind::Line {
                points: relative_points(start, end, bounds),
            }),
            ActiveTool::Arrow => Some(ElementKind::Arrow {
                points: relative_points(start, end, bounds),
                end_arrowhead: true,
                start_arrowhead: false,
            }),
            // Text tool: show a dashed rectangle as the box being sized.
            // The font size is fixed (style-bar default), so the box height
            // is exactly one line — the drag only sets the wrap width.
            ActiveTool::Text => {
                let mut style = self.style.clone();
                style.stroke_style = StrokeStyle::Dashed;
                style.roughness = 0.0;
                let one_line = WBounds::new(
                    bounds.x,
                    bounds.y,
                    bounds.w,
                    self.text_font_size * LINE_HEIGHT,
                );
                let mut draft = Element::new(ElementKind::Rectangle, one_line, style);
                draft.seed = seed;
                self.draft = Some(draft);
                return;
            }
            _ => None,
        };
        if let Some(kind) = kind {
            let mut draft = Element::new(kind, bounds, self.style.clone());
            draft.seed = seed;
            self.draft = Some(draft);
        }
    }

    fn on_left_up(&mut self, event: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        let _ = window;
        e2e_debug(&format!(
            "left_up pos=({:.0},{:.0}) drag_pending={}",
            event.position.x,
            event.position.y,
            !matches!(self.drag, DragState::Idle)
        ));
        // A click/drag release on the settings page belongs to the page.
        if self.settings_open {
            return;
        }
        // A drag that ends over the AI panel is abandoned (the release point
        // maps to an occluded canvas region). Reset the drag state so the
        // canvas doesn't stay stuck mid-draw, but don't commit anything.
        if self.over_ai_panel(event.position, window, cx) {
            self.drag = DragState::Idle;
            cx.notify();
            return;
        }
        // Same for the left explorer panel.
        if self.over_explorer(event.position) {
            self.drag = DragState::Idle;
            cx.notify();
            return;
        }
        let world = self.to_world(event.position);
        match std::mem::take(&mut self.drag) {
            DragState::Drawing { start, seed } => {
                // Click without drag creates a default-sized shape; a drag
                // commits the draft. The Text tool skips this default-draft
                // creation — a plain click makes a natural-width text box.
                if self.tool != ActiveTool::Text && self.draft.is_none() {
                    let size = 120.0;
                    let end = WPoint::new(start.x + size, start.y + size * 0.75);
                    self.update_draft(start, end, false, seed);
                }
                if self.tool == ActiveTool::Text {
                    // Decide drag vs click by the actual release position, not
                    // the draft bounds (which may be absent for a click).
                    let dragged = start.distance(world) > 8.0;
                    self.history.record(&self.scene);
                    let el = if dragged {
                        // The drag fixes only the wrap width. The font size
                        // comes from the style-bar default; the box height
                        // starts at one line and grows with the content.
                        let b = self
                            .draft
                            .as_ref()
                            .map(|d| d.bounds)
                            .unwrap_or_else(|| WBounds::from_corners(start, world));
                        let mut el = self.new_text_element(WPoint::new(b.x, b.y), String::new());
                        if let ElementKind::Text { wrap_width, .. } = &mut el.kind {
                            *wrap_width = Some(b.w.max(self.text_font_size * 2.0).max(20.0));
                        }
                        el
                    } else {
                        // Plain click: natural-width text box (no wrapping).
                        self.new_text_element(start, String::new())
                    };
                    self.draft = None; // discard the dashed preview
                    let id = self.scene.add(el);
                    self.pending_measure.push(id);
                    self.mark_dirty();
                    self.selection = vec![id];
                    self.start_editing(id, true, cx);
                } else if let Some(mut el) = self.draft.take() {
                    if matches!(
                        el.kind,
                        ElementKind::Line { .. } | ElementKind::Arrow { .. }
                    ) && world.distance(start) < 1e-6
                    {
                        // zero-length line: skip
                    } else {
                        if el.is_point_based() {
                            el.normalize_point_bounds();
                        }
                        self.history.record(&self.scene);
                        let id = self.scene.add(el);
                        self.selection = vec![id];
                        self.mark_dirty();
                        self.tool = ActiveTool::Select;
                    }
                }
            }
            DragState::Freedraw { collector, seed } => {
                // A single sample (tap without movement) commits as a round
                // ink dot — Excalidraw behavior, see dot_geometry.
                if collector.len() >= 1 {
                    self.history.record(&self.scene);
                    let stroke = collector.finish();
                    let mut el = Element::from_absolute_points(
                        |points| ElementKind::Freedraw {
                            points,
                            widths: stroke.widths,
                        },
                        stroke.points,
                        self.style.clone(),
                    );
                    // Reuse the drag seed so the committed stroke looks
                    // exactly like the draft shown while drawing.
                    el.seed = seed;
                    self.scene.add(el);
                    self.mark_dirty();
                    // Keep the pen active and don't select the stroke
                    // (Excalidraw behavior): the user can continue writing
                    // the next stroke immediately.
                }
            }
            DragState::CanvasDraw {
                element_id,
                collector,
                style,
            } => {
                // Commit the stroke into the canvas's pixel-buffer journal
                // (an undoable mutation of that element, not a new element).
                // A single sample commits as a dot, same as freedraw.
                let alive = self
                    .scene
                    .get(element_id)
                    .is_some_and(|e| matches!(e.kind, ElementKind::Canvas { .. }));
                if alive && collector.len() >= 1 {
                    let stroke = collector.finish();
                    let stroke_widths = stroke.widths.clone();
                    // Wet list stays parallel to strokes: record the bloom
                    // BEFORE appending, keyed at the pre-commit stroke count.
                    let count_before = self
                        .scene
                        .get(element_id)
                        .map(|e| e.canvas_strokes().len())
                        .unwrap_or(0);
                    self.canvas_cache
                        .stroke_committed(element_id, count_before, style.brush);
                    self.history.record(&self.scene);
                    if let Some(el) = self.scene.get_mut(element_id) {
                        let origin = WPoint::new(el.bounds.x, el.bounds.y);
                        let s = CanvasStroke {
                            points: stroke.points.iter().map(|p| *p - origin).collect(),
                            widths: stroke.widths,
                            color: style.color,
                            width: style.width,
                            brush: style.brush,
                            opacity: style.opacity,
                        };
                        if let Some(strokes) = el.canvas_strokes_mut() {
                            strokes.push(s);
                        }
                    }
                    // 跨边界一笔的画布外段落成矢量笔迹（同色同宽同宽度
                    // 比例），端点正好落在画布边界上，与画布内光栅段首尾
                    // 相接——一笔跨出画布不再断成两截。
                    if let Some(bounds) = self.scene.get(element_id).map(|e| e.bounds) {
                        for (run_pts, run_widths) in
                            crate::scene::outside_runs(&stroke.points, &stroke_widths, &bounds)
                        {
                            let mut el = Element::from_absolute_points(
                                |points| ElementKind::Freedraw {
                                    points,
                                    widths: run_widths,
                                },
                                run_pts,
                                self.style.clone(),
                            );
                            el.style.stroke = style.color;
                            el.style.stroke_width = style.width;
                            el.style.opacity = style.opacity;
                            el.style.brush = match style.brush {
                                CanvasBrush::DryBrush => Some(crate::scene::Brush::DryBrush),
                                _ => None,
                            };
                            self.scene.add(el);
                        }
                    }
                    self.mark_dirty();
                    // Like freedraw: keep drawing without changing tool or
                    // selection.
                }
            }
            _ => {}
        }
        // End any temporary modifier-drag gesture (Shift=sketch, Ctrl=pan): the
        // current tool was never changed, so clearing the flags returns the
        // editor to it.
        self.temp_pen = false;
        self.temp_pan = false;
        cx.notify();
    }

    fn on_middle_up(&mut self, event: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings_open {
            return;
        }
        if self.over_ai_panel(event.position, window, cx) {
            // Reset any in-progress pan so the canvas doesn't stay stuck.
            if matches!(self.drag, DragState::Panning { .. }) {
                self.drag = DragState::Idle;
                cx.notify();
            }
            return;
        }
        if self.over_explorer(event.position) {
            if matches!(self.drag, DragState::Panning { .. }) {
                self.drag = DragState::Idle;
                cx.notify();
            }
            return;
        }
        if matches!(self.drag, DragState::Panning { .. }) {
            self.drag = DragState::Idle;
            cx.notify();
        }
    }

    fn on_scroll(&mut self, event: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        // Presentation mode locks the camera: one page fills the view
        // exactly, and a wheel zoom would let the neighbors leak in.
        if self.presenting.is_some() {
            return;
        }
        // The settings page scrolls its own content; don't zoom/pan the canvas
        // underneath while it's open.
        if self.settings_open {
            return;
        }
        // Let the AI panel's messages area handle its own scroll; don't zoom/pan
        // the canvas when the wheel turns over the panel.
        if self.over_ai_panel(event.position, window, cx) {
            return;
        }
        // Same for the left explorer tree (it scrolls its own content).
        if self.over_explorer(event.position) {
            return;
        }
        self.auto_fit = false;
        let delta = event.delta.pixel_delta(px(20.0));
        if event.modifiers.control || event.modifiers.platform {
            let factor = (-delta.y.to_f64() * 0.002).exp();
            self.camera
                .zoom_at(factor, event.position, self.canvas_origin());
        } else if event.modifiers.shift {
            // Horizontal pan. GPUI's Windows backend already transposes
            // shift+vertical-wheel into the X axis (delta.x set, delta.y=0),
            // so pan by delta.x. (delta.y is kept as a fallback for platforms
            // that don't transpose, e.g. some trackpads.)
            let dx = if delta.x.to_f64() != 0.0 {
                delta.x
            } else {
                delta.y
            };
            self.camera.pan_by_screen(dx, px(0.0));
        } else {
            self.camera.pan_by_screen(delta.x, delta.y);
        }
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing.is_none() {
            return;
        }
        let key = event.keystroke.key.as_str();
        let shift = event.keystroke.modifiers.shift;
        let ctrl = event.keystroke.modifiers.control || event.keystroke.modifiers.platform;
        // Only intercept editing control keys here. Character keys must fall
        // through to GPUI's translate_message path so WM_CHAR is generated and
        // reaches replace_text_in_range via EntityInputHandler. Calling
        // stop_propagation on a character key would suppress WM_CHAR entirely.
        let handled = if key == "escape" {
            // Esc commits the edit; switch to Select and select a freshly
            // created text element so it can be moved/styled immediately.
            if let Some(new_id) = self.commit_editing(window, cx) {
                self.tool = ActiveTool::Select;
                self.selection = vec![new_id];
                cx.notify();
            }
            true
        } else if let Some(ed) = self.editing.as_mut() {
            match key {
                "enter" => {
                    ed.session.insert("\n");
                    true
                }
                "backspace" => {
                    ed.session.backspace();
                    true
                }
                "delete" => {
                    ed.session.delete_forward();
                    true
                }
                "left" => {
                    ed.session.move_left(shift);
                    true
                }
                "right" => {
                    ed.session.move_right(shift);
                    true
                }
                "up" => {
                    ed.session.move_vertical(-1, shift);
                    true
                }
                "down" => {
                    ed.session.move_vertical(1, shift);
                    true
                }
                "home" => {
                    ed.session.move_home(shift);
                    true
                }
                "end" => {
                    ed.session.move_end(shift);
                    true
                }
                "a" if ctrl => {
                    ed.session.select_all();
                    true
                }
                // Character and other keys: do NOT handle here — let GPUI
                // translate the keystroke to WM_CHAR so text input flows in.
                _ => false,
            }
        } else {
            false
        };
        if handled {
            cx.stop_propagation();
        }
        cx.notify();
    }

    /// Fires on every modifier change (key down AND key up), so the hover cursor
    /// and toolbar highlight can react instantly to pressing/releasing Ctrl or
    /// Shift — without this, modifier state only refreshes on the next mouse
    /// move, which feels sluggish.
    fn on_modifiers_changed(
        &mut self,
        event: &ModifiersChangedEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.modifiers = event.modifiers;
        cx.notify();
        // On Windows the system cursor only refreshes on WM_SETCURSOR (mouse
        // move), so pressing/releasing Ctrl/Shift wouldn't change the visible
        // cursor until the mouse next moves. Apply it directly here, in sync
        // with the highlight that the repaint already draws — both driven by
        // the same cursor_style() so they can't drift apart.
        crate::platform::refresh_cursor(window, self.cursor_style());
    }

    // ------------------------------------------------------------------
    // selection helpers

    fn selection_bounds_world(&self) -> Option<WBounds> {
        let mut iter = self.selection.iter().filter_map(|id| self.scene.get(*id));
        let first = iter.next()?;
        Some(iter.fold(first.bounds, |acc, el| acc.union(&el.bounds)))
    }

    fn world_bounds_to_screen(&self, b: WBounds) -> Bounds<Pixels> {
        let origin = self
            .camera
            .world_to_screen(WPoint::new(b.x, b.y), self.canvas_origin());
        Bounds {
            origin,
            size: size(self.camera.scale(b.w), self.camera.scale(b.h)),
        }
    }

    /// Screen-space polyline points of the single selected line/arrow plus
    /// its curved-line-type flag. None unless exactly one line/arrow is
    /// selected and no text edit is in progress.
    fn selected_line_screen_points(&self) -> Option<(ElementId, Vec<Point<Pixels>>, bool)> {
        if self.selection.len() != 1 || self.editing.is_some() {
            return None;
        }
        let el = self.scene.get(self.selection[0])?;
        if !matches!(
            el.kind,
            ElementKind::Line { .. } | ElementKind::Arrow { .. }
        ) {
            return None;
        }
        let origin = self.canvas_origin();
        Some((
            el.id,
            el.absolute_points()
                .iter()
                .map(|p| self.camera.world_to_screen(*p, origin))
                .collect(),
            el.style.line_type == LineType::Curved,
        ))
    }

    /// Screen-space control-point handle rects (vertices + segment midpoints)
    /// of the single selected line/arrow, for hit-testing and rendering.
    fn selected_line_point_handles(
        &self,
    ) -> Option<(ElementId, Vec<(PointTarget, Bounds<Pixels>)>)> {
        let (id, pts, curved) = self.selected_line_screen_points()?;
        Some((id, point_handle_rects(&pts, curved)))
    }

    /// Re-wrap and re-place the bound labels of the given containers after
    /// their bounds changed (vertex edits). Mirrors the tail of the Resizing
    /// drag arm; the render measure pass re-centers each label.
    fn update_container_labels(&mut self, container_ids: &[ElementId]) {
        let bounds: Vec<(ElementId, WBounds)> = container_ids
            .iter()
            .filter_map(|id| self.scene.get(*id).map(|c| (*id, c.bounds)))
            .collect();
        for el in &mut self.scene.elements {
            if container_ids.contains(&el.id) {
                continue;
            }
            let Some(cid) = el.container_id() else {
                continue;
            };
            let Some((_, cb)) = bounds.iter().find(|(id, _)| *id == cid) else {
                continue;
            };
            if let ElementKind::Text { wrap_width, .. } = &mut el.kind {
                *wrap_width = Some(cb.w.max(10.0));
                self.pending_measure.push(el.id);
            }
        }
    }

    /// Screen-space origin of the text being edited. A bound label is
    /// centered in its container using the *live* content size, so the text
    /// stays centered while typing. Pass `content` (width, height in screen
    /// px) when the caller already computed it to avoid re-shaping.
    fn editing_origin(
        &self,
        el: &Element,
        ed: &EditingState,
        content: Option<(Pixels, Pixels)>,
        window: &Window,
    ) -> Point<Pixels> {
        let base = |this: &Self| {
            this.camera
                .world_to_screen(WPoint::new(el.bounds.x, el.bounds.y), this.canvas_origin())
        };
        let Some(cid) = ed.container_id else {
            return base(self);
        };
        let Some(cb) = self.scene.get(cid).map(|c| c.bounds) else {
            return base(self);
        };
        let (w, h) = match content {
            Some(v) => v,
            None => {
                let text = ed.session.text();
                let color = color_u32(0x000000, 1.0);
                let shaped = self.text_cache.shaped(
                    &text,
                    ed.font_size,
                    &ed.font_family,
                    ed.wrap_width,
                    color,
                    &self.camera,
                    window,
                );
                let w = shaped
                    .lines
                    .iter()
                    .map(|l| l.width)
                    .fold(px(0.0), |a, b| a.max(b));
                (w, shaped.line_height * shaped.lines.len() as f32)
            }
        };
        let tl = self
            .camera
            .world_to_screen(WPoint::new(cb.x, cb.y), self.canvas_origin());
        let center = self.camera.world_to_screen(
            WPoint::new(cb.x + cb.w * 0.5, cb.y + cb.h * 0.5),
            self.canvas_origin(),
        );
        let x = match ed.text_align {
            TextAlign::Left => tl.x,
            TextAlign::Center => center.x - w / 2.0,
            TextAlign::Right => tl.x + self.camera.scale(cb.w) - w,
        };
        point(x, center.y - h / 2.0)
    }

    /// Box width used for line alignment while editing: the wrap width for
    /// standalone wrapped text; the content width otherwise (bound labels).
    fn editing_box_width(&self, ed: &EditingState, lines: &[ShapedTextLine]) -> Pixels {
        let content_w = lines.iter().map(|l| l.width).fold(px(0.0), |a, b| a.max(b));
        match (ed.wrap_width, ed.container_id) {
            (Some(ww), None) => self.camera.scale(ww).max(content_w),
            _ => content_w,
        }
    }

    /// Map a screen point to a char offset in the currently-edited text.
    fn char_index_for_screen(&self, screen: Point<Pixels>, window: &Window) -> Option<usize> {
        let ed = self.editing.as_ref()?;
        let el = self.scene.get(ed.element_id)?;
        let text = ed.session.text();
        let color = color_u32(0x000000, 1.0);
        let shaped = self.text_cache.shaped(
            &text,
            ed.font_size,
            &ed.font_family,
            ed.wrap_width,
            color,
            &self.camera,
            window,
        );
        if shaped.lines.is_empty() {
            return Some(0);
        }
        let lines = shaped.lines;
        let line_height = shaped.line_height;
        let origin = self.editing_origin(el, ed, None, window);
        let offsets = line_offsets(&lines, self.editing_box_width(ed, &lines), ed.text_align);
        let rel_y = (screen.y - origin.y).to_f64();
        let line_idx = ((rel_y / line_height.to_f64()).floor() as isize)
            .clamp(0, lines.len() as isize - 1) as usize;
        let rel_x = screen.x - (origin.x + offsets[line_idx]);
        let line = &lines[line_idx];
        let byte_in_line = line
            .line
            .index_for_x(rel_x)
            .unwrap_or(line.byte_range.len())
            .min(line.byte_range.len());
        let global_byte = line.byte_range.start + byte_in_line;
        Some(ed.session.rope.byte_to_char(global_byte))
    }

    /// Screen-space caret rect for a char offset in the editing session:
    /// (top-left position, line height).
    fn caret_screen_rect(
        &self,
        el: &Element,
        ed: &EditingState,
        char_off: usize,
        window: &Window,
    ) -> Option<(Point<Pixels>, Pixels)> {
        let text = ed.session.text();
        let color = color_u32(0x000000, 1.0);
        let shaped = self.text_cache.shaped(
            &text,
            ed.font_size,
            &ed.font_family,
            ed.wrap_width,
            color,
            &self.camera,
            window,
        );
        let lines = shaped.lines;
        let line_height = shaped.line_height;
        if lines.is_empty() {
            return None;
        }
        let byte = ed.session.rope.char_to_byte(char_off);
        let origin = self.editing_origin(el, ed, None, window);
        let offsets = line_offsets(&lines, self.editing_box_width(ed, &lines), ed.text_align);
        for (i, line) in lines.iter().enumerate() {
            let in_line = byte >= line.byte_range.start
                && (byte <= line.byte_range.end || i == lines.len() - 1);
            if in_line {
                let x = line
                    .line
                    .x_for_index((byte - line.byte_range.start).min(line.byte_range.len()));
                return Some((
                    point(origin.x + offsets[i] + x, origin.y + line_height * i as f32),
                    line_height,
                ));
            }
        }
        None
    }
}

fn relative_points(start: WPoint, end: WPoint, bounds: WBounds) -> Vec<WPoint> {
    let origin = WPoint::new(bounds.x, bounds.y);
    vec![start - origin, end - origin]
}

/// Position a bound label on its container (keeping its size): horizontal
/// placement follows `align`, vertical placement is always centered.
fn place_label(b: &mut WBounds, container: WBounds, align: TextAlign) {
    b.x = match align {
        TextAlign::Left => container.x,
        TextAlign::Center => container.x + (container.w - b.w) * 0.5,
        TextAlign::Right => container.x + container.w - b.w,
    };
    b.y = container.y + (container.h - b.h) * 0.5;
}

// ---------------------------------------------------------------------
// EntityInputHandler: IME + text input for the canvas text editor
// ---------------------------------------------------------------------

impl EntityInputHandler for BoardView {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        _adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let ed = self.editing.as_ref()?;
        let text = ed.session.text();
        let start = utf16_to_utf8(&text, range.start);
        let end = utf16_to_utf8(&text, range.end);
        text.get(start..end).map(str::to_string)
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let ed = self.editing.as_ref()?;
        Some(UTF16Selection {
            range: ed.session.utf16_selection(),
            reversed: false,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        let ed = self.editing.as_ref()?;
        let marked = ed.session.marked.clone()?;
        let text = ed.session.text();
        let start = utf8_to_utf16(
            &text,
            crate::text::char_to_byte(&ed.session.rope, marked.start),
        );
        let end = utf8_to_utf16(
            &text,
            crate::text::char_to_byte(&ed.session.rope, marked.end),
        );
        Some(start..end)
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ed) = self.editing.as_mut() {
            ed.session.marked = None;
            cx.notify();
        }
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(ed) = self.editing.as_mut() {
            ed.session.replace_utf16_range(range, text);
            cx.notify();
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        new_text: &str,
        new_selected_range: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(ed) = self.editing.as_mut() {
            ed.session
                .replace_and_mark_utf16_range(range, new_text, new_selected_range);
            cx.notify();
        }
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        _element_bounds: Bounds<Pixels>,
        window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let ed = self.editing.as_ref()?;
        let el = self.scene.get(ed.element_id)?;
        let text = ed.session.text();
        let byte_off = utf16_to_utf8(&text, range_utf16.end);
        let char_off = ed.session.rope.byte_to_char(byte_off);
        let (origin, line_height) = self.caret_screen_rect(el, ed, char_off, window)?;
        Some(Bounds {
            origin,
            size: size(px(2.0), line_height),
        })
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let char_off = self.char_index_for_screen(point, window)?;
        let ed = self.editing.as_ref()?;
        let text = ed.session.text();
        let byte = crate::text::char_to_byte(&ed.session.rope, char_off);
        Some(utf8_to_utf16(&text, byte))
    }
}

// ---------------------------------------------------------------------
// Painting
// ---------------------------------------------------------------------

struct TextPaintItem {
    lines: std::sync::Arc<Vec<ShapedTextLine>>,
    /// Per-line horizontal offset within the box (text alignment).
    line_offsets: Vec<Pixels>,
    origin: Point<Pixels>,
    line_height: Pixels,
    bounds: Bounds<Pixels>,
    background: Option<Hsla>,
}

/// Per-line x offset of each shaped line inside a box of `box_width`,
/// following the text alignment.
fn line_offsets(lines: &[ShapedTextLine], box_width: Pixels, align: TextAlign) -> Vec<Pixels> {
    lines
        .iter()
        .map(|l| {
            let slack = (box_width - l.width).max(px(0.0));
            match align {
                TextAlign::Left => px(0.0),
                TextAlign::Center => slack / 2.0,
                TextAlign::Right => slack,
            }
        })
        .collect()
}

struct EditingPaint {
    item: TextPaintItem,
    text_bounds: Bounds<Pixels>,
    /// Visible text-box frame drawn around the text being edited; None for
    /// bound labels (the container outline is the frame).
    frame_quad: Option<PaintQuad>,
    selection_quads: Vec<PaintQuad>,
    marked_quads: Vec<PaintQuad>,
    caret_quad: Option<PaintQuad>,
}

struct BoardPaint {
    /// Canvas surface color (blackboard theme); painted before everything.
    background: Option<PaintQuad>,
    grid: Vec<PaintQuad>,
    /// Slide-page frames (scene/pages.rs): border strips + the page-title
    /// label, painted under the elements.
    page_frames: Vec<PaintQuad>,
    page_labels: Vec<TextPaintItem>,
    /// Vector paths and raster washes, in scene order: a wash sits where its
    /// element was painted, under that element's outline and over everything
    /// before it.
    paths: Vec<PaintOp>,
    /// Wash textures retired before this frame's list was built, so that
    /// none of them is in it; the paint phase frees them.
    wash_stale: Vec<Arc<RenderImage>>,
    /// Embedded images (Image elements), painted under the vector paths.
    images: Vec<ImagePaintItem>,
    /// Raster canvases paint their surface through `images` too; these frame
    /// borders go on top of the surfaces but under the vector ink.
    canvas_frames: Vec<PaintQuad>,
    texts: Vec<TextPaintItem>,
    editing: Option<EditingPaint>,
    selection_outline: Option<PaintQuad>,
    handles: Vec<PaintQuad>,
    marquee: Option<PaintQuad>,
}

/// One image element ready to paint: screen-space display rect + the decoded
/// asset. The image fills the rect exactly (aspect is baked into the
/// element's world bounds at insert time).
struct ImagePaintItem {
    bounds: Bounds<Pixels>,
    image: Arc<RenderImage>,
}

impl BoardView {
    /// Attach `el`'s raster wash to its paint op. Until the wash is at hand
    /// the op paints its flat glazes — or the wash of another resolution,
    /// stretched.
    fn resolve_wash(
        &self,
        el: &Element,
        mut wash: crate::render::rough::WashOp,
        scale: f64,
    ) -> PaintOp {
        let image = match self.wash_cache.image(el, scale) {
            WashDraw::Ready(image) => Some(image),
            WashDraw::Pending(older) => older,
        };
        if let Some(image) = image {
            let rect = image.world_rect((el.bounds.x, el.bounds.y));
            wash.image = Some((self.world_bounds_to_screen(rect), image));
        }
        PaintOp::Wash(wash)
    }

    fn build_paint(&self, viewport: Bounds<Pixels>, window: &Window) -> BoardPaint {
        let origin = viewport.origin;
        let margin = px(120.0);
        let view_world_tl = self.camera.screen_to_world(
            point(viewport.origin.x - margin, viewport.origin.y - margin),
            origin,
        );
        let view_world_br = self.camera.screen_to_world(
            point(
                viewport.origin.x + viewport.size.width + margin,
                viewport.origin.y + viewport.size.height + margin,
            ),
            origin,
        );
        let view_world = WBounds::from_corners(view_world_tl, view_world_br);

        // Board surface: a custom background color (e.g. the dark green of a
        // blackboard theme) covers the whole viewport beneath grid/content.
        // The dot grid keeps its fixed color — on dark surfaces it reads as
        // faint chalk dust.
        let background = self
            .canvas_background
            .map(|c| gpui::fill(viewport, color_u32(c, 1.0)));

        let grid = if self.show_grid {
            dot_grid(&self.camera, viewport, color_u32(GRID_COLOR, 1.0))
        } else {
            Vec::new()
        };

        // Slide-page frames: a thin border around each page rect plus the
        // "N. 标题" label at its top-left, so pages read as pages. Painted
        // under the elements (a dark page fill later can sit on top).
        // Hidden while presenting — a show is the page content alone.
        let mut page_frames = Vec::new();
        let mut page_labels = Vec::new();
        for (i, p) in self.scene.pages.iter().enumerate() {
            if self.presenting.is_some() {
                break;
            }
            if !p.bounds().inflate(80.0, 80.0).intersects(&view_world) {
                continue;
            }
            // Border strips in world units so the frame zooms with content.
            const T: f64 = 2.5;
            let strips = [
                WBounds::new(p.x, p.y, p.w, T),           // top
                WBounds::new(p.x, p.y + p.h - T, p.w, T), // bottom
                WBounds::new(p.x, p.y, T, p.h),           // left
                WBounds::new(p.x + p.w - T, p.y, T, p.h), // right
            ];
            for s in strips {
                page_frames.push(gpui::fill(
                    self.world_bounds_to_screen(s),
                    color_u32(0x9aa0a6, 0.9),
                ));
            }
            let label = format!("{}. {}", i + 1, p.title);
            let shaped = self.text_cache.shaped(
                &label,
                16.0,
                crate::render::HANDWRITTEN_FONT,
                None,
                color_u32(0x6b7280, 1.0),
                &self.camera,
                window,
            );
            let label_w = shaped
                .lines
                .iter()
                .map(|l| l.width)
                .fold(px(1.0), |a: Pixels, b| a.max(b));
            let label_h = shaped.line_height * shaped.lines.len().max(1) as f32;
            let screen_origin = self
                .camera
                .world_to_screen(WPoint::new(p.x, p.y - 30.0), origin);
            let label_bounds = Bounds {
                origin: screen_origin,
                size: size(self.camera.scale(200.0).max(label_w), label_h),
            };
            let offs = line_offsets(&shaped.lines, label_bounds.size.width, TextAlign::Left);
            page_labels.push(TextPaintItem {
                lines: shaped.lines,
                line_offsets: offs,
                origin: screen_origin,
                line_height: shaped.line_height,
                bounds: label_bounds,
                background: None,
            });
        }

        let editing_id = self.editing.as_ref().map(|e| e.element_id);
        let mut paths = Vec::new();
        let mut images = Vec::new();
        let mut canvas_frames = Vec::new();
        let mut texts = Vec::new();

        // Free textures of canvases that left the scene (deleted / swapped
        // by undo) before rebuilding any canvas image this frame.
        self.canvas_cache.retain_scene(&self.scene);
        self.wash_cache.retain_scene(&self.scene);

        // Raster watercolor: hand over what earlier frames queued and take
        // back what the workers finished, before this frame's paint list is
        // built, so that what it retires is not painted again.
        let wash_scale = self.camera.zoom * f64::from(window.scale_factor());
        let washed = self.wash_cache.work(|el| self.render_cache.geometry(el));
        if washed || self.wash_cache.busy() {
            window.request_animation_frame();
        }
        // Taken here, before any element resolves its wash into the list
        // below: a texture retired later in the frame may still be painted
        // by it, and waits for the next frame.
        let wash_stale = self.wash_cache.take_stale();

        for el in &self.scene.elements {
            if !el.bounds.inflate(40.0, 40.0).intersects(&view_world) {
                continue;
            }
            if Some(el.id) == editing_id {
                continue; // painted via the editing session
            }
            match &el.kind {
                ElementKind::Text {
                    text, font_size, ..
                } => {
                    // 文字无描边概念：stroke_none 时回落深色，避免隐形文字。
                    let stroke = if el.style.stroke_none {
                        0x1e1e1e
                    } else {
                        el.style.stroke
                    };
                    let color = color_u32(stroke, el.style.opacity);
                    let bg = el.style.background.map(|c| color_u32(c, el.style.opacity));
                    let shaped = self.text_cache.shaped(
                        text,
                        *font_size,
                        el.font_family(),
                        el.wrap_width(),
                        color,
                        &self.camera,
                        window,
                    );
                    let screen_origin = self
                        .camera
                        .world_to_screen(WPoint::new(el.bounds.x, el.bounds.y), origin);
                    let screen_bounds = Bounds {
                        origin: screen_origin,
                        size: size(
                            self.camera.scale(el.bounds.w.max(1.0)),
                            self.camera.scale(el.bounds.h.max(1.0)),
                        ),
                    };
                    let line_offsets =
                        line_offsets(&shaped.lines, screen_bounds.size.width, el.text_align());
                    texts.push(TextPaintItem {
                        lines: shaped.lines,
                        line_offsets,
                        origin: screen_origin,
                        line_height: shaped.line_height,
                        bounds: screen_bounds,
                        background: bg,
                    });
                }
                ElementKind::Image { asset } => {
                    // Decode lazily (first paint of a given asset); failures
                    // degrade to a skipped element rather than blocking paint.
                    if let Some(img) = self.assets.load(asset) {
                        let screen_origin = self
                            .camera
                            .world_to_screen(WPoint::new(el.bounds.x, el.bounds.y), origin);
                        images.push(ImagePaintItem {
                            bounds: Bounds {
                                origin: screen_origin,
                                size: size(
                                    self.camera.scale(el.bounds.w.max(0.5)),
                                    self.camera.scale(el.bounds.h.max(0.5)),
                                ),
                            },
                            image: img,
                        });
                    }
                }
                ElementKind::Canvas { .. } => {
                    // Live stroke: while drawing into this canvas, append the
                    // in-progress stroke to a clone and rasterize the whole
                    // element — the preview IS the pixel result (web-canvas
                    // feel), not a vector approximation. The cache re-uses
                    // one texture between finger-down frames that captured
                    // nothing (decimation), and swaps in a fresh one (one
                    // full upload) when the fingerprint changes. Idle frames
                    // pass the element as-is: no clone, no raster.
                    let image = match &self.drag {
                        DragState::CanvasDraw {
                            element_id,
                            collector,
                            style,
                        } if *element_id == el.id => {
                            // Live stroke composites over the persistent
                            // base buffer — one stamp per frame, not a
                            // full-canvas re-raster.
                            let live = self.live_canvas_stroke(el, collector, style);
                            self.canvas_cache
                                .image_with_live(el, Some(&live))
                                .unwrap_or_else(|| self.canvas_cache.image(el))
                        }
                        // 落纸晕开：抬笔后的水彩在 WET_MS 内绽放/沉降，
                        // 每帧只重光栅未沉降的尾笔并合成到 base 副本；
                        // 画布不在视口内自然暂停，回视口按墙钟落到沉降态。
                        _ => match self.canvas_cache.image_with_live(el, None) {
                            Some(frame) => {
                                window.request_animation_frame();
                                frame
                            }
                            None => self.canvas_cache.image(el),
                        },
                    };
                    let screen_origin = self
                        .camera
                        .world_to_screen(WPoint::new(el.bounds.x, el.bounds.y), origin);
                    images.push(ImagePaintItem {
                        bounds: Bounds {
                            origin: screen_origin,
                            size: size(
                                self.camera.scale(el.bounds.w.max(0.5)),
                                self.camera.scale(el.bounds.h.max(0.5)),
                            ),
                        },
                        image,
                    });
                    // Frame border: vector quads (crisp at any zoom, not
                    // baked into the buffer) so the surface reads as a
                    // bounded region on the board. World-unit thickness so
                    // it zooms with content, like page frames.
                    const T: f64 = 1.5;
                    let strips = [
                        WBounds::new(el.bounds.x, el.bounds.y, el.bounds.w, T),
                        WBounds::new(el.bounds.x, el.bounds.y + el.bounds.h - T, el.bounds.w, T),
                        WBounds::new(el.bounds.x, el.bounds.y, T, el.bounds.h),
                        WBounds::new(el.bounds.x + el.bounds.w - T, el.bounds.y, T, el.bounds.h),
                    ];
                    for s in strips {
                        canvas_frames.push(gpui::fill(
                            self.world_bounds_to_screen(s),
                            color_u32(0xb0a95f, 0.9),
                        ));
                    }
                }
                _ => {
                    let geom = self.render_cache.geometry(el);
                    paths.extend(
                        crate::render::rough::paint_world_geom(&geom, el, &self.camera, origin)
                            .into_iter()
                            .map(|op| match op {
                                PaintOp::Wash(wash) => self.resolve_wash(el, wash, wash_scale),
                                op => op,
                            }),
                    );
                }
            }
        }

        // In-progress shapes. Their washes are not rasterized — a draft
        // changes every frame — so they show the flat glazes until committed.
        if let Some(draft) = &self.draft {
            paths.extend(ops_for_element(draft, &self.camera, origin));
        }
        if let DragState::Freedraw { collector, seed } = &self.drag {
            // A tap shows its dot immediately on pen-down.
            if collector.len() >= 1 {
                let widths = collector.widths().to_vec();
                let mut draft = Element::from_absolute_points(
                    |points| ElementKind::Freedraw { points, widths },
                    collector.points().to_vec(),
                    self.style.clone(),
                );
                // Stable seed for the whole drag: without it the rough
                // jitter re-randomizes every frame and the line "swims".
                draft.seed = *seed;
                paths.extend(ops_for_element(&draft, &self.camera, origin));
            }
        }

        // Selection overlay. Hidden while text editing: the edited element
        // is in the selection, and the editing frame already highlights it —
        // drawing both would show two overlapping boxes.
        let mut selection_outline = None;
        let mut handle_quads = Vec::new();
        if !self.selection.is_empty()
            && matches!(self.tool, ActiveTool::Select)
            && self.editing.is_none()
        {
            if let Some(bounds) = self.selection_bounds_world() {
                let screen = self.world_bounds_to_screen(bounds);
                // Pad the selection frame to visually enclose rough hand-drawn
                // ink. Overshoot ≈ roughness + half stroke width (the 2.0×
                // max_randomness_offset is the upper bound, but continuous
                // curves like ellipses smooth it out, so use 1.0×).
                // smooth ≈ 1px, sketchy ≈ 2px, bold ≈ 3px (at zoom 1).
                let pad_world = self
                    .selection
                    .iter()
                    .filter_map(|id| self.scene.get(*id))
                    .map(|el| el.style.roughness as f64 + el.style.stroke_width * 0.5)
                    .fold(1.0f64, f64::max);
                let pad = self.camera.scale(pad_world).max(px(2.0));
                let screen = Bounds {
                    origin: point(screen.origin.x - pad, screen.origin.y - pad),
                    size: size(
                        screen.size.width + pad * 2.0,
                        screen.size.height + pad * 2.0,
                    ),
                };
                let sel = color_u32(SELECTION_COLOR, 1.0);
                // While a control point is being dragged, hide both the bbox
                // outline and the resize handles: they overlap the point
                // handles and the stale bbox would be visual noise mid-drag
                // (the points themselves are the frame of reference then).
                let dragging_point = matches!(self.drag, DragState::EditingPoint { .. });
                if !dragging_point {
                    selection_outline = Some(outline(screen, sel, BorderStyle::Solid));
                }
                if !dragging_point {
                    for (_, rect) in handle_rects(screen) {
                        handle_quads.push(quad(
                            rect,
                            px(2.0),
                            color_u32(0xffffff, 1.0),
                            px(1.0),
                            sel,
                            BorderStyle::Solid,
                        ));
                    }
                }
                // Vertex + midpoint control handles of a single selected
                // line/arrow. Painted after the resize handles so they sit on
                // top where they overlap; iterated in reverse so vertices
                // (first in the vec) are painted last, above midpoints.
                if let Some((_, handles)) = self.selected_line_point_handles() {
                    // The handle to highlight: the dragged one (a midpoint
                    // drag highlights the vertex it inserted at seg+1), else
                    // the hovered one.
                    let active = match &self.drag {
                        DragState::EditingPoint { target, .. } => Some(match target {
                            PointTarget::Midpoint(seg) => PointTarget::Vertex(seg + 1),
                            t => *t,
                        }),
                        _ => self.hover_point,
                    };
                    let white = color_u32(0xffffff, 1.0);
                    for (target, rect) in handles.into_iter().rev() {
                        let is_active = active == Some(target);
                        let q = match target {
                            PointTarget::Vertex(_) => quad(
                                rect,
                                px(2.0),
                                if is_active { sel } else { white },
                                px(1.0),
                                sel,
                                BorderStyle::Solid,
                            ),
                            // Midpoints: smaller, translucent blue; solid
                            // while hovered/dragged.
                            PointTarget::Midpoint(_) => quad(
                                rect,
                                px(3.0),
                                if is_active {
                                    sel
                                } else {
                                    color_u32(SELECTION_COLOR, 0.45)
                                },
                                px(1.0),
                                sel,
                                BorderStyle::Solid,
                            ),
                        };
                        handle_quads.push(q);
                    }
                }
            }
        }

        // Marquee overlay.
        let mut marquee = None;
        if let DragState::Marquee { start, current, .. } = &self.drag {
            let b = WBounds::from_corners(*start, *current);
            let screen = self.world_bounds_to_screen(b);
            marquee = Some(quad(
                screen,
                px(0.0),
                color_u32(SELECTION_COLOR, 0.08),
                px(1.0),
                color_u32(SELECTION_COLOR, 0.6),
                BorderStyle::Solid,
            ));
        }

        // Editing session paint.
        let editing = self.build_editing_paint(window);

        BoardPaint {
            background,
            grid,
            page_frames,
            page_labels,
            paths,
            wash_stale,
            images,
            canvas_frames,
            texts,
            editing,
            selection_outline,
            handles: handle_quads,
            marquee,
        }
    }

    fn build_editing_paint(&self, window: &Window) -> Option<EditingPaint> {
        let ed = self.editing.as_ref()?;
        let el = self.scene.get(ed.element_id)?;
        let text = ed.session.text();
        let color = color_u32(
            if el.style.stroke_none {
                0x1e1e1e
            } else {
                el.style.stroke
            },
            el.style.opacity,
        );
        let shaped = self.text_cache.shaped(
            &text,
            ed.font_size,
            &ed.font_family,
            ed.wrap_width,
            color,
            &self.camera,
            window,
        );
        let lines = shaped.lines;
        let line_height = shaped.line_height;
        // Live content size; bound labels center themselves on the container.
        let content_w = lines.iter().map(|l| l.width).fold(px(0.0), |a, b| a.max(b));
        let mut content_h = line_height * lines.len() as f32;
        if let Some(mh) = ed.min_height {
            content_h = content_h.max(self.camera.scale(mh));
        }
        let origin = self.editing_origin(el, ed, Some((content_w, content_h)), window);
        // Box width used for line alignment (see text_bounds below).
        let box_w = self.editing_box_width(ed, &lines);
        let offsets = line_offsets(&lines, box_w, ed.text_align);

        let sel_color = color_u32(SELECTION_COLOR, 0.35);
        let mark_color = color_u32(SELECTION_COLOR, 1.0);

        // Selection highlight.
        let mut selection_quads = Vec::new();
        let sel = ed.session.selection();
        if !sel.is_empty() {
            let start_byte = ed.session.rope.char_to_byte(sel.start);
            let end_byte = ed.session.rope.char_to_byte(sel.end);
            for (i, line) in lines.iter().enumerate() {
                let overlap_start = start_byte.max(line.byte_range.start);
                let overlap_end = end_byte.min(line.byte_range.end);
                if overlap_start < overlap_end
                    || (overlap_start == overlap_end && sel.start == sel.end)
                {
                    let x0 = line.line.x_for_index(
                        (overlap_start - line.byte_range.start).min(line.byte_range.len()),
                    );
                    let x1 = line.line.x_for_index(
                        (overlap_end - line.byte_range.start).min(line.byte_range.len()),
                    );
                    if x1 > x0 {
                        selection_quads.push(fill(
                            Bounds {
                                origin: point(
                                    origin.x + offsets[i] + x0,
                                    origin.y + line_height * i as f32,
                                ),
                                size: size(x1 - x0, line_height),
                            },
                            sel_color,
                        ));
                    }
                }
            }
        }

        // IME marked-text underline.
        let mut marked_quads = Vec::new();
        if let Some(marked) = &ed.session.marked {
            let start_byte = ed.session.rope.char_to_byte(marked.start);
            let end_byte = ed.session.rope.char_to_byte(marked.end);
            for (i, line) in lines.iter().enumerate() {
                let overlap_start = start_byte.max(line.byte_range.start);
                let overlap_end = end_byte.min(line.byte_range.end);
                if overlap_start <= overlap_end && marked.end > marked.start {
                    let x0 = line.line.x_for_index(
                        (overlap_start - line.byte_range.start).min(line.byte_range.len()),
                    );
                    let x1 = line.line.x_for_index(
                        (overlap_end - line.byte_range.start).min(line.byte_range.len()),
                    );
                    marked_quads.push(fill(
                        Bounds {
                            origin: point(
                                origin.x + offsets[i] + x0,
                                origin.y + line_height * (i as f32 + 1.0) - px(2.0),
                            ),
                            size: size((x1 - x0).max(px(2.0)), px(1.5)),
                        },
                        mark_color,
                    ));
                }
            }
        }

        // Caret.
        let caret_quad = if sel.is_empty() {
            self.caret_screen_rect(el, ed, sel.start, window)
                .map(|(pos, lh)| {
                    fill(
                        Bounds {
                            origin: pos,
                            size: size(px(1.5), lh),
                        },
                        color_u32(0x1e1e1e, 1.0),
                    )
                })
        } else {
            None
        };

        // Live bounds computed from the current session text (the scene
        // element's bounds only update on commit). A standalone wrapped box
        // keeps its wrap width so the wrapping boundary is visible; a bound
        // label hugs its content since it's centered on the container.
        let text_bounds = Bounds {
            origin,
            size: size(box_w.max(px(1.0)), content_h.max(px(1.0))),
        };
        // Visible text-box frame while typing, padded a little like
        // Excalidraw's editing outline. A bound label doesn't need one —
        // the container's own outline serves as the frame.
        let pad = px(4.0);
        let frame_quad = (ed.container_id.is_none()).then(|| {
            outline(
                Bounds {
                    origin: point(origin.x - pad, origin.y - pad),
                    size: size(
                        text_bounds.size.width + pad * 2.0,
                        text_bounds.size.height + pad * 2.0,
                    ),
                },
                color_u32(SELECTION_COLOR, 1.0),
                BorderStyle::Dashed,
            )
        });

        Some(EditingPaint {
            item: TextPaintItem {
                lines,
                line_offsets: offsets,
                origin,
                line_height,
                bounds: text_bounds,
                background: el.style.background.map(|c| color_u32(c, el.style.opacity)),
            },
            text_bounds,
            frame_quad,
            selection_quads,
            marked_quads,
            caret_quad,
        })
    }
}

// ---------------------------------------------------------------------
// Render
// ---------------------------------------------------------------------

impl Render for BoardView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = crate::theme::chrome(cx);
        // The 「更多」 popover may have nothing left to show — the window grew,
        // or a panel closed, and every button is back on the bar.
        if self.toolbar_more_open {
            let buttons = self.toolbar_buttons();
            if toolbar_layout(self.toolbar_available(), &buttons).0 == buttons.len() {
                self.toolbar_more_open = false;
            }
        }
        self.sync_toast_margins(cx);
        // Flush pending notices as toasts. Notice sources often run without a
        // Window (async tasks, action handlers); render is where one is finally
        // available, so parked messages become ephemeral toasts here instead of
        // the old persistent bottom bar text.
        if let Some(msg) = self.notice.take() {
            window.push_notification(Notification::info(msg), cx);
        }
        // Camera glide interpolation. Runs ahead of the presenting drift
        // refit (which is skipped while an anim is in flight, so the two
        // never fight); on completion the present-fit bookkeeping syncs.
        if let Some(anim) = self.page_anim {
            let t =
                (anim.started.elapsed().as_millis() as f64 / anim.dur_ms as f64).clamp(0.0, 1.0);
            if t >= 1.0 {
                self.camera = anim.to;
                self.page_anim = None;
                if self.presenting.is_some() {
                    let vp = self.viewport_bounds(cx);
                    self.last_present_fit = Some((vp.size.width.to_f64(), vp.size.height.to_f64()));
                }
            } else {
                let e = t * t * (3.0 - 2.0 * t); // smoothstep
                self.camera.x = anim.from.x + (anim.to.x - anim.from.x) * e;
                self.camera.y = anim.from.y + (anim.to.y - anim.from.y) * e;
                self.camera.zoom = anim.from.zoom + (anim.to.zoom - anim.from.zoom) * e;
            }
        }

        // Presenting camera upkeep: the fullscreen toggle (enter/exit) and
        // window resizes change the viewport a frame after the transition, so
        // re-fit whenever the viewport size drifts from the last fit. This is
        // what keeps the current slide exactly centered and filled.
        if let Some(i) = self.presenting {
            if self.page_anim.is_none() {
                let vp = self.viewport_bounds(cx);
                let size = (vp.size.width.to_f64(), vp.size.height.to_f64());
                if self.last_seen_viewport != Some(size) {
                    self.last_seen_viewport = Some(size);
                    self.present_resize_at = Some(std::time::Instant::now());
                }
                // The fullscreen transition and window resizes arrive in
                // stages; fit only after the viewport has been quiet for a
                // moment, so the slide never visibly chases the window.
                let settled = self
                    .present_resize_at
                    .map(|t| t.elapsed() >= std::time::Duration::from_millis(150))
                    .unwrap_or(true);
                if settled && self.last_present_fit != Some(size) {
                    if let Some(p) = self.scene.pages.get(i) {
                        let mut cam = self.camera;
                        cam.zoom_to_rect_exact(p.bounds(), vp.size);
                        self.camera = cam;
                        self.last_present_fit = Some(size);
                        self.present_debut = false;
                    }
                }
            }
        }

        // Page-fit follow: after a flip (or exiting a show) the camera sits
        // on the current page. While the user leaves it untouched, a window
        // resize re-fits automatically — the manual 翻页-to-recenter dance,
        // made automatic. Any manual pan/zoom drops the follow instead of
        // yanking the user back.
        if self.presenting.is_none() && self.page_anim.is_none() {
            if let Some((fit_cam, fit_size)) = self.page_fit {
                let vp = self.viewport_bounds(cx);
                let size = (vp.size.width.to_f64(), vp.size.height.to_f64());
                if size != fit_size {
                    if self.camera == fit_cam {
                        if let Some(i) = self.current_page_index() {
                            if let Some(p) = self.scene.pages.get(i) {
                                let mut cam = self.camera;
                                fit_into_clear_area(&mut cam, p.bounds(), vp);
                                self.camera = cam;
                                self.page_fit = Some((cam, size));
                            }
                        } else {
                            self.page_fit = None;
                        }
                    } else {
                        // The user panned/zoomed away — stop following.
                        self.page_fit = None;
                    }
                }
            }
        }

        // Bring the camera to a freshly AI-created page. Deferred from
        // apply_canvas_op (which runs inside the AiPanel's update, where
        // reading the panel's width would panic); render runs outside any
        // update stack. Skipped while presenting so the deck view isn't
        // hijacked mid-presentation.
        if let Some(i) = self.pending_page_focus.take() {
            if self.presenting.is_none() {
                self.auto_fit = false;
                if let Some(p) = self.scene.pages.get(i) {
                    let bounds = p.bounds();
                    let vp = self.viewport_bounds(cx);
                    let mut cam = self.camera;
                    fit_into_clear_area(&mut cam, bounds, vp);
                    self.camera = cam;
                    // Arm resize-follow from this fit (covers exiting a show,
                    // where the fullscreen restore lands frames later).
                    self.page_fit = Some((cam, (vp.size.width.to_f64(), vp.size.height.to_f64())));
                }
            }
        }

        // Refine bounds of freshly-inserted text elements now that we have
        // access to the text system.
        if !self.pending_measure.is_empty() {
            let pending = std::mem::take(&mut self.pending_measure);
            for id in pending {
                let info = self.scene.get(id).and_then(|el| match &el.kind {
                    ElementKind::Text {
                        text,
                        font_size,
                        font_family,
                        wrap_width,
                        min_height,
                        ..
                    } => Some((
                        text.clone(),
                        *font_size,
                        font_family.clone(),
                        *wrap_width,
                        *min_height,
                    )),
                    _ => None,
                });
                if let Some((text, font_size, font_family, wrap_width, min_height)) = info {
                    let (mut w, h) = measure_text(
                        &text,
                        font_size,
                        wrap_width,
                        min_height,
                        &font_family,
                        window,
                    );
                    let cid = self.scene.get(id).and_then(|el| el.container_id());
                    // Standalone wrapped boxes keep their wrap width; bound
                    // labels hug their content width (see commit_editing).
                    if cid.is_none() {
                        if let Some(ww) = wrap_width {
                            w = ww.max(w);
                        }
                    }
                    let cb = cid.and_then(|cid| self.scene.get(cid)).map(|c| c.bounds);
                    // Center-anchored text keeps its center line when the
                    // measured width replaces the estimate.
                    let center = self
                        .scene
                        .get(id)
                        .filter(|el| el.is_center_anchored())
                        .map(|el| el.bounds.x + el.bounds.w / 2.0);
                    if let Some(el) = self.scene.get_mut(id) {
                        el.bounds.w = w.max(1.0);
                        el.bounds.h = h.max(1.0);
                        if let Some(c) = center {
                            el.bounds.x = c - w.max(1.0) / 2.0;
                        }
                        // A bound label keeps its alignment on the container.
                        if let Some(cb) = cb {
                            let align = el.text_align();
                            place_label(&mut el.bounds, cb, align);
                        }
                    }
                }
            }
        }

        let this = cx.entity();
        let focus = self.focus_handle.clone();
        let editing = self.editing.is_some();

        // Compute the canvas cursor BEFORE constructing the canvas element so
        // it can be applied to the canvas's own hitbox (GPUI picks the cursor
        // from the topmost element under the pointer; setting it on the outer
        // div alone is overridden by the canvas's default).
        let cursor = self.cursor_style();

        // Hidden while presenting — needed here to decide the canvas inset.
        let presenting = self.presenting.is_some();
        // With the explorer open, start the canvas at the panel's right edge
        // so canvas_bounds (the camera's viewport) tracks the *visible* area:
        // fit/zoom anchoring, pointer→world math, and the visible-region
        // report to the agent all follow the sidebar automatically.
        let canvas_inset = self.explorer_open && !presenting;

        let mut canvas_el = canvas(
            {
                let this = this.clone();
                move |bounds, window, cx| {
                    let viewport = window.viewport_size();
                    this.update(cx, |v, cx| {
                        v.canvas_bounds = bounds;
                        v.follow_viewport_resize(viewport, cx);
                        v.follow_visible_area(cx);
                    });
                    let view = this.read(cx);
                    view.build_paint(bounds, window)
                }
            },
            {
                let focus = focus.clone();
                move |bounds, paint: BoardPaint, window, cx| {
                    if let Some(q) = paint.background {
                        window.paint_quad(q);
                    }
                    // 纸纹材质：纹理铺在底色之上、网格与内容之下 ——
                    // 纸是画的一部分。
                    let view = this.read(cx);
                    if let Some(kind) = view.canvas_texture {
                        let tile = &view.paper_tiles[match kind {
                            PaperTexture::Grain => 0,
                            PaperTexture::Kraft => 1,
                            PaperTexture::Chalkboard => 2,
                        }];
                        let ts = px(256.0);
                        let cols = ((bounds.size.width / ts).ceil()) as i32 + 1;
                        let rows = ((bounds.size.height / ts).ceil()) as i32 + 1;
                        for r in 0..rows {
                            for c in 0..cols {
                                let origin = point(
                                    bounds.origin.x + px(c as f32 * 256.0),
                                    bounds.origin.y + px(r as f32 * 256.0),
                                );
                                let _ = window.paint_image(
                                    Bounds::new(origin, size(ts, ts)),
                                    Bounds::new(origin, size(ts, ts)),
                                    gpui::Corners::all(px(0.0)),
                                    tile.clone(),
                                    0,
                                    false,
                                );
                            }
                        }
                    }
                    for q in paint.grid {
                        window.paint_quad(q);
                    }
                    for q in paint.page_frames {
                        window.paint_quad(q);
                    }
                    for item in &paint.page_labels {
                        paint_text_item(item, window, cx);
                    }
                    // Embedded images: under the vector ink (a flat layer —
                    // z-order actions reorder images among themselves only).
                    // Raster canvas surfaces paint in this same layer.
                    for item in &paint.images {
                        let _ = window.paint_image(
                            item.bounds,
                            item.bounds,
                            gpui::Corners::all(px(0.0)),
                            item.image.clone(),
                            0,
                            false,
                        );
                    }
                    // Canvas frame borders: over the surfaces, under the ink.
                    for q in paint.canvas_frames {
                        window.paint_quad(q);
                    }
                    // Free sprite-atlas textures replaced or evicted during
                    // build_paint (new stroke / resize / deletion). Safe here:
                    // the stale images are never referenced by this frame's
                    // scene, and this runs after every paint_image above.
                    // A fresh short-lived read: the paper-tile `view` borrow
                    // above must not extend past this point.
                    let stale = this.read(cx).canvas_cache.take_stale();
                    for img in stale {
                        let _ = window.drop_image(img);
                    }
                    for op in paint.paths {
                        match op {
                            PaintOp::Path(rp) => window.paint_path(rp.path, rp.color),
                            PaintOp::Wash(wash) => match wash.image {
                                Some((bounds, image)) => {
                                    let _ = window.paint_image(
                                        bounds,
                                        bounds,
                                        gpui::Corners::all(px(0.0)),
                                        image.image.clone(),
                                        0,
                                        false,
                                    );
                                }
                                None => {
                                    for rp in wash.fallback {
                                        window.paint_path(rp.path, rp.color);
                                    }
                                }
                            },
                        }
                    }
                    // Textures of washes replaced or dropped before this
                    // frame's list was built: nothing paints them any more.
                    for img in paint.wash_stale {
                        let _ = window.drop_image(img);
                    }
                    for item in &paint.texts {
                        paint_text_item(item, window, cx);
                    }
                    if let Some(ed) = &paint.editing {
                        if let Some(q) = &ed.frame_quad {
                            window.paint_quad(q.clone());
                        }
                        for q in &ed.selection_quads {
                            window.paint_quad(q.clone());
                        }
                        paint_text_item(&ed.item, window, cx);
                        for q in &ed.marked_quads {
                            window.paint_quad(q.clone());
                        }
                        if let Some(q) = &ed.caret_quad {
                            window.paint_quad(q.clone());
                        }
                        window.handle_input(
                            &focus,
                            ElementInputHandler::new(ed.text_bounds, this.clone()),
                            cx,
                        );
                    }
                    if let Some(q) = paint.selection_outline {
                        window.paint_quad(q);
                    }
                    for q in paint.handles {
                        window.paint_quad(q);
                    }
                    if let Some(q) = paint.marquee {
                        window.paint_quad(q);
                    }
                }
            },
        )
        .absolute()
        .inset_0();
        if canvas_inset {
            canvas_el = canvas_el.left(px(Self::EXPLORER_W));
        }
        let canvas_el = canvas_el.cursor(cursor);

        // Windows-only in-app title bar (None on macOS, which uses the native
        // set_menus bar). Computed before the chain so the builder doesn't hold
        // a borrow of `self`/`cx` alongside the chain's own use. Hidden while
        // presenting, where the page should own the whole window.
        let menubar = if cfg!(target_os = "windows") && !presenting {
            Some(self.render_title_bar(window, cx))
        } else {
            None
        };

        div()
            .key_context(if presenting {
                "Presenting"
            } else if editing {
                "Editor"
            } else {
                "Board"
            })
            .track_focus(&self.focus_handle)
            .size_full()
            .flex()
            .flex_col()
            .relative()
            .overflow_hidden()
            .bg(rgb(BG_COLOR))
            .font_family(".SystemUIFont")
            .text_color(theme.foreground)
            .cursor(cursor)
            .on_action(cx.listener(|this, _: &Undo, window, cx| this.undo(window, cx)))
            .on_action(cx.listener(|this, _: &Redo, window, cx| this.redo(window, cx)))
            .on_action(cx.listener(|this, _: &SaveScene, _window, cx| this.save(cx)))
            .on_action(cx.listener(|this, _: &OpenScene, window, cx| this.open(window, cx)))
            .on_action(
                cx.listener(|this, _: &DeleteSelection, _window, cx| this.delete_selection(cx)),
            )
            .on_action(cx.listener(|this, _: &BringToFront, _window, cx| {
                this.reorder_layers(LayerOp::ToFront, cx)
            }))
            .on_action(cx.listener(|this, _: &SendToBack, _window, cx| {
                this.reorder_layers(LayerOp::ToBack, cx)
            }))
            .on_action(cx.listener(|this, _: &BringForward, _window, cx| {
                this.reorder_layers(LayerOp::Forward, cx)
            }))
            .on_action(cx.listener(|this, _: &SendBackward, _window, cx| {
                this.reorder_layers(LayerOp::Backward, cx)
            }))
            .on_action(cx.listener(|this, _: &CancelOp, window, cx| this.cancel(window, cx)))
            .on_action(cx.listener(|this, _: &ZoomIn, _window, cx| this.zoom_by(1.25, cx)))
            .on_action(cx.listener(|this, _: &ZoomOut, _window, cx| this.zoom_by(0.8, cx)))
            .on_action(cx.listener(|this, _: &ZoomReset, _window, cx| this.zoom_reset(cx)))
            .on_action(cx.listener(|this, _: &SelectTool, window, cx| {
                this.set_tool(ActiveTool::Select, window, cx)
            }))
            .on_action(cx.listener(|this, _: &HandTool, window, cx| {
                this.set_tool(ActiveTool::Hand, window, cx)
            }))
            .on_action(cx.listener(|this, _: &RectTool, window, cx| {
                this.set_tool(ActiveTool::Rectangle, window, cx)
            }))
            .on_action(cx.listener(|this, _: &DiamondTool, window, cx| {
                this.set_tool(ActiveTool::Diamond, window, cx)
            }))
            .on_action(cx.listener(|this, _: &EllipseTool, window, cx| {
                this.set_tool(ActiveTool::Ellipse, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ArrowTool, window, cx| {
                this.set_tool(ActiveTool::Arrow, window, cx)
            }))
            .on_action(cx.listener(|this, _: &LineTool, window, cx| {
                this.set_tool(ActiveTool::Line, window, cx)
            }))
            .on_action(cx.listener(|this, _: &PenTool, window, cx| {
                this.set_tool(ActiveTool::Pen, window, cx)
            }))
            .on_action(cx.listener(|this, _: &TextTool, window, cx| {
                this.set_tool(ActiveTool::Text, window, cx)
            }))
            .on_action(cx.listener(|this, _: &EraserTool, window, cx| {
                this.set_tool(ActiveTool::Eraser, window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &ToggleAi, window, cx| this.toggle_ai_panel(window, cx)),
            )
            .on_action(cx.listener(|this, _: &CheckForUpdates, _window, cx| {
                this.check_for_updates(cx, false)
            }))
            .on_action(cx.listener(|_, _: &About, window, cx| {
                window.open_alert_dialog(cx, move |alert, _, _| {
                    alert
                        .title("关于无界白板")
                        .description(
                            DescriptionList::new()
                                .columns(1)
                                .label_width(px(72.0))
                                .item("版本", format!("v{}", env!("CARGO_PKG_VERSION")), 1)
                                .item("简介", "无限手绘白板 —— AI 智能体直接在画布上作画。", 1)
                                .item("许可证", "AGPL-3.0 开源", 1),
                        )
                        .ok_text("知道了")
                        .on_ok(|_, _, _| true)
                });
            }))
            .on_action(cx.listener(|this, _: &GotoPrevPage, _window, cx| this.goto_prev_page(cx)))
            .on_action(cx.listener(|this, _: &GotoNextPage, _window, cx| this.goto_next_page(cx)))
            .on_action(cx.listener(|this, _: &PresentStart, window, cx| {
                this.start_presenting(window, cx);
            }))
            .on_action(cx.listener(|this, _: &PresentExit, window, cx| {
                this.exit_presenting(window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenSettings, window, cx| {
                this.open_settings(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleExplorer, _window, cx| {
                this.toggle_explorer(cx);
            }))
            .on_action(cx.listener(|this, _: &InsertImage, window, cx| {
                this.insert_image_via_dialog(window, cx);
            }))
            .on_action(cx.listener(|this, _: &PasteImage, _window, cx| {
                this.paste_image(cx);
            }))
            .on_action(cx.listener(|this, _: &InsertCanvas, _window, cx| {
                this.insert_canvas(cx);
            }))
            .on_action(cx.listener(|this, _: &NewBoard, window, cx| {
                this.new_board(window, cx);
            }))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_left_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_right_down))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::on_middle_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_left_up))
            .on_mouse_up(MouseButton::Middle, cx.listener(Self::on_middle_up))
            // While presenting, pointer movement drives the auto-hiding page
            // controls (separate from on_mouse_move, which is view-only).
            .when(presenting, |d| {
                d.on_mouse_move(cx.listener(|this, _: &MouseMoveEvent, _, cx| {
                    this.bump_present_chrome(cx);
                }))
            })
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_scroll(cx.listener(Self::on_scroll))
            .on_key_down(cx.listener(Self::on_key_down))
            .on_modifiers_changed(cx.listener(Self::on_modifiers_changed))
            .when_some(menubar, |d, bar| d.child(bar))
            .child(
                // Inner container: canvas + all floating chrome. It is the
                // flex item below the menu bar; `relative()` keeps the
                // absolute-positioned chrome (toolbar `top_3`, zoom bar
                // `bottom_3`, AI panel `right_0/top_0`) anchored here, and
                // `flex_1().min_h_0()` makes it fill the remaining height.
                // Presentation mode renders canvas + overlay only.
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(canvas_el)
                    .when(presenting, |d| {
                        let d = if self.present_debut {
                            // Black veil until the settled fit: the show opens
                            // on a black field like PowerPoint's, then the
                            // slide appears already centered and filled.
                            d.child(div().absolute().inset_0().bg(gpui::black()))
                        } else {
                            d
                        };
                        let d = match self.fade_veil {
                            Some(v) => {
                                let o = v.opacity_at(std::time::Instant::now()).unwrap_or(0.0);
                                if o > 0.001 {
                                    d.child(div().absolute().inset_0().bg(gpui::black().opacity(o)))
                                } else {
                                    d
                                }
                            }
                            None => d,
                        };
                        d.child(self.render_present_overlay(cx))
                    })
                    .when(!presenting, |d| {
                        d.child(self.render_toolbar(cx))
                            .child(self.render_style_bar(cx))
                            .child(self.render_element_info(cx))
                            .child(self.render_zoom_bar(cx))
                            .child(self.render_page_bar(cx))
                            .child(self.render_notice_bar(cx))
                            .children(self.render_context_menu(window))
                            .when(self.explorer_open, |d| d.child(self.render_explorer(cx)))
                            .children(self.ai_panel.clone())
                            // Settings page paints above every other chrome
                            // (AI panel included) — it's a full-area page.
                            .when(self.settings_open, |d| d.child(self.settings_page.clone()))
                    }),
            )
    }
}

fn paint_text_item(item: &TextPaintItem, window: &mut Window, cx: &mut App) {
    // Background fill (behind the text) if the element has a background color.
    if let Some(bg) = item.background {
        window.paint_quad(fill(item.bounds, bg));
    }
    for (i, line) in item.lines.iter().enumerate() {
        let origin = point(
            item.origin.x + item.line_offsets.get(i).copied().unwrap_or(px(0.0)),
            item.origin.y + item.line_height * i as f32,
        );
        let _ = line.line.paint(
            origin,
            item.line_height,
            gpui::TextAlign::Left,
            None,
            window,
            cx,
        );
    }
}

// ---------------------------------------------------------------------
// Chrome: toolbar / style bar / zoom bar / notice bar
// ---------------------------------------------------------------------

const STROKE_COLORS: [u32; 6] = [0x1e1e1e, 0xffffff, 0xe03131, 0x2f9e44, 0x1971c2, 0xf08c00];
const BG_COLORS: [Option<u32>; 5] = [
    None,
    Some(0xffc9c9),
    Some(0xb2f2bb),
    Some(0xa5d8ff),
    Some(0xffec99),
];
const STROKE_WIDTHS: [(f64, f32); 3] = [(1.0, 1.0), (2.0, 2.0), (4.0, 4.0)];
/// Font size presets: (font size in world units, glyph icon size in px).
/// The button icon is an "A" drawn at increasing sizes, Excalidraw-style.
const TEXT_SIZES: [(f64, f32); 4] = [(16.0, 10.0), (24.0, 13.0), (36.0, 16.0), (56.0, 19.0)];

/// The floating surface every bar sits on: the kit `Toolbar` — it sizes the
/// buttons, moves keyboard focus along them with the arrow keys and announces
/// the group as a toolbar — styled as the board's translucent card. The canvas
/// shows through faintly so the floating chrome reads as part of the board
/// instead of stickers on it. Theme-aware in both light and dark modes.
fn floating_toolbar(id: &'static str, cx: &App) -> Toolbar {
    let theme = cx.theme();
    Toolbar::new(id)
        // The buttons at their full height: the toolbar's default size shrinks
        // them to 24 px, too small a target for the tools. The minimum height,
        // padding and gap stay at the tight layout the board's bars have always
        // had.
        .with_size(gpui_component::Size::Medium)
        .min_h_8()
        .p_1()
        .gap_1()
        .bg(theme.popover.opacity(0.7))
        .border_1()
        .border_color(theme.border.opacity(0.6))
        .rounded_lg()
        .shadow_lg()
}

/// The bars' translucent card as a plain container, for chrome that is not a
/// toolbar: the style bar's stack of rows. Presses on it stay off the canvas.
fn floating_card(cx: &App) -> Div {
    let theme = cx.theme();
    div()
        .flex()
        .items_center()
        .gap_1()
        .p_1()
        .bg(theme.popover.opacity(0.7))
        .border_1()
        .border_color(theme.border.opacity(0.6))
        .rounded_lg()
        .shadow_lg()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}

/// Keeps a mouse press on a bar from reaching the canvas beneath it, where the
/// board's own mouse-down handler would start a canvas action. The kit
/// `Toolbar` takes no event handlers, so the shield is the div around it.
fn shielded(bar: impl IntoElement) -> Div {
    div()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(bar)
}

/// A compact text button for the bars, beside the icon buttons: the kit
/// `Button`, ghost like them.
fn bar_text_button(id: impl Into<gpui::ElementId>, label: &'static str) -> Button {
    Button::new(id).compact().ghost().px_2().child(label)
}

/// The style bar's rows of choices, in the order each row shows them. Each
/// row is one kit `ToggleGroup` that always has a choice in force.
const FILL_STYLES: [(&str, FillStyle); 5] = [
    ("纹", FillStyle::Hachure),
    ("密", FillStyle::Dense),
    ("实", FillStyle::Solid),
    ("彩", FillStyle::Watercolor),
    ("渐", FillStyle::Gradient),
];
const BRUSHES: [(&str, Option<Brush>); 3] = [
    ("钢笔", None),
    ("铅笔", Some(Brush::Pencil)),
    ("飞白", Some(Brush::DryBrush)),
];
const CANVAS_BRUSHES: [(&str, CanvasBrush); 3] = [
    ("水彩", CanvasBrush::Watercolor),
    ("钢笔", CanvasBrush::Ink),
    ("飞白", CanvasBrush::DryBrush),
];
/// Font family pickers, with the hint that names them.
const FONT_FAMILIES: [(&str, &str); 2] = [
    (crate::render::HANDWRITTEN_FONT, "手写体"),
    (crate::render::SYSTEM_FONT, "印刷体"),
];
const ALIGNMENTS: [(TextAlign, &str); 3] = [
    (TextAlign::Left, "左对齐"),
    (TextAlign::Center, "居中"),
    (TextAlign::Right, "右对齐"),
];
const ROUGHNESS_OPTIONS: [(f32, &str); 3] = [(0.0, "规整"), (1.0, "略抖"), (2.0, "手绘")];
const LINE_TYPES: [(LineType, &str); 2] =
    [(LineType::Straight, "直线"), (LineType::Curved, "曲线")];

/// The item a single-choice `ToggleGroup` settled on. The kit reports a
/// click on the checked item as "nothing checked"; for a row where one
/// choice is always in force that is no change, so it reads as none.
fn picked(next: &[bool]) -> Option<usize> {
    next.iter().position(|&checked| checked)
}

/// What a fill style is called, for its toggle's tooltip.
fn fill_style_name(fs: FillStyle) -> &'static str {
    match fs {
        FillStyle::Hachure => "排线填充",
        FillStyle::Dense => "密排填充",
        FillStyle::Solid => "实心填充",
        FillStyle::Watercolor => "水彩填充",
        FillStyle::Gradient => "渐变填充",
    }
}

/// What a brush does, for its toggle's tooltip.
fn brush_hint(br: Option<Brush>) -> &'static str {
    match br {
        None | Some(Brush::Ink) => "钢笔：实心墨迹",
        Some(Brush::Pencil) => "铅笔：颗粒细线",
        Some(Brush::DryBrush) => "飞白：断续干笔",
    }
}

/// The glyph a font size or font family toggle shows: "A" / "Aa" drawn at
/// that size, in that font — the glyph is the preview.
fn option_glyph(glyph_px: f32, text: &'static str, font_family: Option<&'static str>) -> Div {
    div()
        .text_size(px(glyph_px))
        .line_height(px(glyph_px + 4.0))
        .when_some(font_family, |glyph, family| glyph.font_family(family))
        .child(text)
}

/// An icon inside a style bar toggle, at the bar's icon size.
fn option_icon(icon: impl IntoElement) -> Div {
    div().size(px(crate::icons::S)).child(icon)
}

/// A toolbar button's hover tooltip. With the action the button stands for it
/// goes through the kit, which draws the shortcut as a key badge looked up
/// from the action's real key binding — placement, show delay and clamping
/// are the component library's job. A button without an action gets its label.
fn toolbar_tooltip(button: Button, spec: &ToolBarButton) -> Button {
    match spec.binding {
        Some(binding) => {
            button.tooltip_with_action(spec.label, binding.action, Some(binding.context))
        }
        None => button.tooltip(SharedString::from(spec.label)),
    }
}

/// A square icon button for the toolbars, built from the kit `Button` so the
/// hover tooltip, focus ring and pressed/hover states come from the library.
fn bar_icon_button(
    id: impl Into<gpui::ElementId>,
    active: bool,
    icon_child: impl IntoElement,
    cx: &App,
) -> Button {
    let theme = cx.theme();
    let button = Button::new(id)
        .compact()
        .child(div().size(px(crate::icons::S)).child(icon_child))
        .ghost()
        .aria_selected(active);
    if active {
        // A quiet accent tint rather than the kit's saturated `.primary()` fill:
        // the toolbar can show several "on" buttons at once (explorer toggle plus
        // the current tool), and a row of bold primary blocks reads as noisy. This
        // also keeps the glyph on the light `accent` surface it was designed for,
        // so the icon colour stays `accent_foreground` (see `icon_color`).
        button.bg(theme.accent)
    } else {
        button
    }
}

/// One toolbar button, ready for the bar: its glyph, tooltip and selection state.
fn toolbar_button(spec: &ToolBarButton, cx: &App) -> Button {
    toolbar_tooltip(
        bar_icon_button(
            spec.id.clone(),
            spec.active,
            (spec.icon)(icon_color(spec.active, cx)),
            cx,
        ),
        spec,
    )
}

/// Icon color: accent when active, foreground otherwise.
///
/// Active toolbar buttons paint the light `accent` tint (see
/// `bar_icon_button`), which is what `accent_foreground` is designed to sit on.
fn icon_color(active: bool, cx: &App) -> Hsla {
    let theme = cx.theme();
    if active {
        theme.accent_foreground
    } else {
        theme.foreground
    }
}

/// Debug-build tracing for the auto-update flow. stderr goes nowhere in
/// release builds (windows_subsystem), so this is compiled out there.
fn upd_trace(msg: impl std::fmt::Display) {
    if cfg!(debug_assertions) {
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        eprintln!("[updater {ts}] {msg}");
    }
}

// --- Windows in-app title bar --------------------------------------------
// GPUI's Windows backend renders nothing for `set_menus` (it only stores the
// definitions), so without a native bar the app has no File/Edit/View entries
// on Windows. gpui-kit's `AppMenuBar` fills that gap: it renders the menus we
// hand to gpui-component's `GlobalState` and brings its own dropdowns,
// hover-to-switch and key-hint badges. We only supply the surrounding strip
// (window drag + caption buttons), because the window opens with
// `appears_transparent: true` and therefore has no OS-drawn title bar. macOS
// keeps the native screen-top menu, so this is gated at the call site by
// `cfg!(target_os = "windows")`.

/// Bar height (px). Compact but an easy click target.
const MENU_BAR_HEIGHT: f32 = 30.0;

/// A visible rect as four plain numbers, to tell one from the next.
fn visible_rect(vp: Bounds<Pixels>) -> (f32, f32, f32, f32) {
    (
        f32::from(vp.origin.x),
        f32::from(vp.origin.y),
        f32::from(vp.size.width),
        f32::from(vp.size.height),
    )
}

/// The room a fit keeps free around what it fits, so the floating chrome
/// stays off it: across the top of the canvas the toolbar (40px, 13px below
/// the title bar, with its shadow), along the bottom the page, zoom and
/// conversation bars (40px, 12px up), and air at the sides.
const FIT_TOP_INSET: f32 = 64.0;
const FIT_BOTTOM_INSET: f32 = 64.0;
const FIT_SIDE_INSET: f32 = 40.0;

/// Fit `bounds` into the part of the visible area `vp` that the floating
/// chrome leaves free, centred in it: the toolbar over the top of a page and
/// the bars over its bottom edge are what a fit is for. `zoom_to_fit`'s 15%
/// was less than the chrome takes on a default-sized window.
fn fit_into_clear_area(camera: &mut Camera, bounds: WBounds, vp: Bounds<Pixels>) {
    if bounds.w <= 0.0 || bounds.h <= 0.0 {
        return;
    }
    let area = Size {
        width: (vp.size.width - px(FIT_SIDE_INSET) * 2.0).max(px(1.0)),
        height: (vp.size.height - px(FIT_TOP_INSET) - px(FIT_BOTTOM_INSET)).max(px(1.0)),
    };
    camera.zoom_to_rect_exact(bounds, area);
    // That centred `bounds` in an area of this size from the canvas's corner;
    // the clear area is inset from it, at the sides as much one way as the
    // other and lower down at the top.
    camera.x -= f64::from(px(FIT_SIDE_INSET)) / camera.zoom;
    camera.y -= f64::from(px(FIT_TOP_INSET)) / camera.zoom;
}

#[cfg(test)]
mod fit_tests {
    use super::{fit_into_clear_area, FIT_BOTTOM_INSET, FIT_SIDE_INSET, FIT_TOP_INSET};
    use crate::camera::Camera;
    use crate::scene::WBounds;
    use gpui::{point, px, Bounds, Pixels, Size};

    /// The canvas of a 1440×900 window with the AI panel docked: 1080 wide.
    fn viewport() -> Bounds<Pixels> {
        Bounds {
            origin: point(px(0.0), px(0.0)),
            size: Size {
                width: px(1080.0),
                height: px(900.0),
            },
        }
    }

    /// Where a world x and y land on the canvas.
    fn lands(cam: &Camera, x: f64, y: f64) -> (f64, f64) {
        ((x - cam.x) * cam.zoom, (y - cam.y) * cam.zoom)
    }

    #[test]
    fn a_tall_page_lands_between_the_toolbar_and_the_bars() {
        // A portrait slide: its height is what limits the fit.
        let page = WBounds::new(2400.0, 0.0, 900.0, 1600.0);
        let mut cam = Camera::default();
        fit_into_clear_area(&mut cam, page, viewport());
        let (left, top) = lands(&cam, page.x, page.y);
        let (right, bottom) = lands(&cam, page.x + page.w, page.y + page.h);
        assert!(
            (top - f64::from(FIT_TOP_INSET)).abs() < 1e-6,
            "top at {top}"
        );
        assert!(
            (bottom - (900.0 - f64::from(FIT_BOTTOM_INSET))).abs() < 1e-6,
            "bottom at {bottom}"
        );
        // Centred across, with the whole page on the canvas.
        assert!((left - (1080.0 - right)).abs() < 1e-6, "{left} .. {right}");
        assert!(left > f64::from(FIT_SIDE_INSET) && right < 1080.0 - f64::from(FIT_SIDE_INSET));
    }

    #[test]
    fn a_wide_fit_leaves_air_at_the_sides_and_stays_centred() {
        // Wider, in proportion, than the clear area: its width limits the fit.
        let content = WBounds::new(-500.0, 200.0, 4000.0, 1000.0);
        let mut cam = Camera::default();
        fit_into_clear_area(&mut cam, content, viewport());
        let (left, top) = lands(&cam, content.x, content.y);
        let (right, bottom) = lands(&cam, content.x + content.w, content.y + content.h);
        assert!(
            (left - f64::from(FIT_SIDE_INSET)).abs() < 1e-6,
            "left at {left}"
        );
        assert!(
            (right - (1080.0 - f64::from(FIT_SIDE_INSET))).abs() < 1e-6,
            "{right}"
        );
        // Centred between the toolbar and the bars, well clear of both.
        let middle = (top + bottom) / 2.0;
        let clear_middle =
            f64::from(FIT_TOP_INSET + (900.0 - FIT_TOP_INSET - FIT_BOTTOM_INSET) / 2.0);
        assert!((middle - clear_middle).abs() < 1e-6, "middle at {middle}");
        assert!(top > f64::from(FIT_TOP_INSET));
    }

    #[test]
    fn nothing_to_fit_moves_nothing() {
        let before = Camera {
            x: 30.0,
            y: -20.0,
            zoom: 2.0,
        };
        let mut cam = before;
        fit_into_clear_area(&mut cam, WBounds::new(0.0, 0.0, 0.0, 1600.0), viewport());
        assert_eq!((cam.x, cam.y, cam.zoom), (before.x, before.y, before.zoom));
    }
}

/// One button of the top toolbar, as `BoardView::toolbar_buttons` lists them.
#[derive(Clone)]
struct ToolBarButton {
    id: gpui::ElementId,
    /// Tooltip text; on the 「更多」 popover it is the row's label.
    label: &'static str,
    active: bool,
    /// A divider stands between this button and the one before it.
    sep_before: bool,
    icon: fn(Hsla) -> gpui::AnyElement,
    /// The action the button stands for, when it has one. Its tooltip then
    /// shows the shortcut read from the action's real key binding.
    binding: Option<ToolBarBinding>,
    action: Rc<dyn Fn(&mut BoardView, &mut Window, &mut Context<BoardView>)>,
}

/// The key context of the board itself, where the toolbar's bindings live.
const BOARD_KEYS: &str = "Board";

/// The action a toolbar button stands for, and the key context its bindings
/// live in.
#[derive(Clone, Copy)]
struct ToolBarBinding {
    action: &'static dyn gpui::Action,
    context: &'static str,
}

/// The toolbar's `top_3` below the menu bar.
const TOOLBAR_TOP: f32 = 12.0;
/// How tall the bars are: `floating_toolbar`'s `p_1` and 1 px borders around
/// its 32 px rows.
const BAR_HEIGHT: f32 = 42.0;
/// Width of one `bar_icon_button` on a bar.
const BAR_BUTTON_W: f32 = 36.0;
/// `floating_toolbar`'s `gap_1`, between two of its children.
const BAR_GAP: f32 = 4.0;
/// A `bar_divider`: its 1 px line and its `mx_1`.
const BAR_DIVIDER_W: f32 = 9.0;
/// `floating_toolbar`'s `p_1`, on both sides.
const BAR_PADDING: f32 = 8.0;
/// Air the toolbar keeps to the side panels when it has to be cut short.
const BAR_MARGIN: f32 = 8.0;
/// Width of the toolbar's 「更多」 popover.
const TOOLBAR_MORE_W: f32 = 208.0;

/// Where the kit puts the app's toasts, given the width of the AI panel
/// docked on the right (0 when it is closed or compact): below the toolbar,
/// and clear of the panel. The toolbar sits under the menu bar on Windows.
/// Edits the theme in place — a caller outside `render` follows with
/// `cx.refresh_windows()` so that a toast already showing moves.
fn place_toasts(panel: f32, cx: &mut App) {
    let menu_bar = if cfg!(target_os = "macos") {
        0.0
    } else {
        MENU_BAR_HEIGHT
    };
    let top = px(menu_bar + TOOLBAR_TOP + BAR_HEIGHT + 8.0);
    let right = px(panel + 16.0);
    let margins = &mut gpui_component::theme::Theme::global_mut(cx)
        .notification
        .margins;
    if margins.top == top && margins.right == right {
        return;
    }
    margins.top = top;
    margins.right = right;
}

/// The vertical divider between two groups of toolbar buttons: the kit
/// `Separator`, at the height and margins `BAR_DIVIDER_W` assumes.
fn bar_divider() -> Separator {
    Separator::vertical().h_5().mx_1()
}

/// The width a toolbar takes with `buttons` buttons and `dividers` dividers.
fn bar_width(buttons: usize, dividers: usize) -> f32 {
    let children = buttons + dividers;
    if children == 0 {
        return 0.0;
    }
    BAR_PADDING
        + buttons as f32 * BAR_BUTTON_W
        + dividers as f32 * BAR_DIVIDER_W
        + (children - 1) as f32 * BAR_GAP
}

/// How the toolbar fits in `available` px: how many of its leading buttons go
/// on the bar, and how wide that bar is. All of them when the whole bar fits;
/// otherwise as many as leave room — with air on both sides — for the 「更多」
/// button that holds the rest.
fn toolbar_layout(available: f32, buttons: &[ToolBarButton]) -> (usize, f32) {
    let dividers = |upto: usize| {
        buttons[..upto]
            .iter()
            .enumerate()
            .filter(|(i, button)| *i > 0 && button.sep_before)
            .count()
    };
    let n = buttons.len();
    let full = bar_width(n, dividers(n));
    if available >= full {
        return (n, full);
    }
    for keep in (0..n).rev() {
        // The kept buttons, a divider, and the 「更多」 button.
        let width = bar_width(keep + 1, dividers(keep) + usize::from(keep > 0));
        if width + 2.0 * BAR_MARGIN <= available || keep == 0 {
            return (keep, width);
        }
    }
    (0, bar_width(1, 0))
}

#[cfg(test)]
mod toolbar_layout_tests {
    use super::{bar_width, toolbar_layout, BoardView, ToolBarButton};
    use gpui::{div, Context, IntoElement, Window};
    use std::rc::Rc;

    fn button(sep_before: bool) -> ToolBarButton {
        ToolBarButton {
            id: "test".into(),
            label: "test",
            binding: None,
            active: false,
            sep_before,
            icon: |_| div().into_any_element(),
            action: Rc::new(|_: &mut BoardView, _: &mut Window, _: &mut Context<BoardView>| {}),
        }
    }

    /// The toolbar as `toolbar_buttons` lays it out: 18 buttons, a divider in
    /// front of the first tool, of 撤销 and of 保存.
    fn toolbar() -> Vec<ToolBarButton> {
        let mut buttons: Vec<ToolBarButton> = (0..18).map(|_| button(false)).collect();
        for at in [1, 13, 16] {
            buttons[at].sep_before = true;
        }
        buttons
    }

    #[test]
    fn a_wide_window_shows_every_button() {
        let (keep, width) = toolbar_layout(1366.0 - 236.0 - 360.0, &toolbar());
        assert_eq!(keep, 18);
        assert_eq!(width, 763.0);
    }

    #[test]
    fn a_narrow_strip_hands_the_rest_to_more() {
        // 1280 px with both side panels open.
        let (keep, width) = toolbar_layout(1280.0 - 236.0 - 360.0, &toolbar());
        assert_eq!(keep, 14);
        assert!(
            width + 16.0 <= 684.0,
            "the shortened bar has air on both sides"
        );
        // Taking one more button would not fit.
        assert!(bar_width(16, 2) + 16.0 > 684.0);
    }

    #[test]
    fn a_tiny_strip_keeps_only_more() {
        let (keep, width) = toolbar_layout(60.0, &toolbar());
        assert_eq!(keep, 0);
        assert_eq!(width, bar_width(1, 0));
    }
}
/// Width of each window caption button (minimize / maximize / close). Windows
/// caption buttons are typically ~46px; matches the visual weight of the
/// 30px-tall bar.
const WIN_BTN_W: f32 = 46.0;

/// One window caption button (minimize / maximize-or-restore / close).
///
/// The click is handled directly via `on_click` calling the GPUI `Window`
/// methods (`minimize_window` / `zoom_window` / quit), the same approach
/// gpui-component's `ControlIcon` uses on Linux. We deliberately do NOT use
/// `window_control_area(Min/Max/Close)` here: that route relies on GPUI's
/// non-client `HTMINBUTTON`/`HTMAXBUTTON`/`HTCLOSE` handling, which only fires
/// when the NC mouse-down/up isn't consumed by an element - but the board's
/// `on_left_down` (on the outer div) intercepts it, so the native path never
/// triggers. `on_click` is reliable because it dispatches through the normal
/// client mouse event regardless. `on_mouse_down` stops propagation so clicking
/// a caption button doesn't also start a canvas action.
fn window_control_button(
    id: &'static str,
    icon: IconName,
    hover_bg: impl Into<Hsla>,
    hover_fg: impl Into<Hsla>,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    let theme = crate::theme::chrome(cx);
    let hover_bg = hover_bg.into();
    let hover_fg = hover_fg.into();
    div()
        .id(id)
        .w(px(WIN_BTN_W))
        .h_full()
        .flex()
        .items_center()
        .justify_center()
        .text_color(theme.foreground)
        .hover(|s| s.bg(hover_bg).text_color(hover_fg))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(on_click)
        .child(Icon::new(icon))
        .test_support()
}

/// Group stored sessions by their bound board (workspace-relative path) for
/// the explorer's session level. Unbound sessions (untitled boards) don't
/// appear in the tree.
fn group_sessions_by_board() -> HashMap<String, Vec<SessionMeta>> {
    let mut sessions: HashMap<String, Vec<SessionMeta>> = HashMap::new();
    for meta in list_sessions() {
        if let Some(board) = meta.board.clone() {
            sessions.entry(board).or_default().push(meta);
        }
    }
    sessions
}

/// An explorer folder's icon, which is also its state: closed while its
/// contents are folded away, open while they show.
fn folder_icon(expanded: bool, color: Hsla) -> Icon {
    Icon::new(if expanded {
        IconName::FolderOpen
    } else {
        IconName::Folder
    })
    .text_color(color)
}

/// An explorer board's icon: a blank page while its conversations are folded
/// away (or there are none), a page with its lines showing while they show.
fn board_icon(conversations_showing: bool, color: Hsla) -> Icon {
    Icon::new(if conversations_showing {
        IconName::FileText
    } else {
        IconName::File
    })
    .text_color(color)
}

/// The explorer row id of a stored conversation: its board's
/// workspace-relative path and the session id.
fn explorer_session_id(rel: &str, sid: &str) -> String {
    format!("explorer-session::{rel}::{sid}")
}

/// A folder or board row's hover-revealed actions: ＋ adds a board inside
/// the folder or starts a conversation for the board; ✎ renames it.
fn explorer_row_actions(view: &Entity<BoardView>, rel: &str, is_folder: bool) -> impl IntoElement {
    let add = {
        let (view, rel) = (view.clone(), rel.to_string());
        let id = if is_folder {
            "explorer-add"
        } else {
            "explorer-new-session"
        };
        let on_click: fn(&mut BoardView, String, &mut Window, &mut Context<BoardView>) =
            if is_folder {
                |this, rel, window, cx| this.create_board_in(Some(rel), window, cx)
            } else {
                |this, rel, window, cx| this.new_session_for(rel, window, cx)
            };
        explorer_action_button(
            SharedString::from(format!("{id}::{rel}")),
            Icon::new(IconName::Plus),
            view,
            move |this, window, cx| on_click(this, rel.clone(), window, cx),
        )
    };
    let rename = {
        let (view, rel) = (view.clone(), rel.to_string());
        explorer_action_button(
            SharedString::from(format!("explorer-rename::{rel}")),
            Icon::new(gpui_kit_assets::IconName::Pencil),
            view,
            move |this, window, cx| {
                // Boards show and rename the stem only — the extension is
                // an implementation detail (appended on commit).
                let name = Path::new(&rel);
                let current = match if is_folder {
                    name.file_name()
                } else {
                    name.file_stem()
                } {
                    Some(n) => n.to_string_lossy().to_string(),
                    None => String::new(),
                };
                this.start_renaming(rel.clone(), is_folder, current, window, cx);
            },
        )
    };
    h_flex().items_center().gap_0p5().child(add).child(rename)
}

/// An explorer row's hover-revealed action (＋ / ✎). Its press must not
/// reach the row, which would take it as a click and toggle the level.
fn explorer_action_button(
    id: SharedString,
    icon: Icon,
    view: Entity<BoardView>,
    on_click: impl Fn(&mut BoardView, &mut Window, &mut Context<BoardView>) + 'static,
) -> Button {
    Button::new(id)
        .xsmall()
        .ghost()
        .icon(icon)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, cx| view.update(cx, |this, cx| on_click(this, window, cx)))
}

impl BoardView {
    /// The settings-gear / minimize-or-restore / close button group on the
    /// right of the menu bar. The maximize icon swaps to a restore glyph when
    /// the window is already maximized. Close quits (single-window app:
    /// closing the window quits the process, matching the "退出" menu item).
    fn window_controls(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let theme = crate::theme::chrome(cx);
        let max_icon = if window.is_maximized() {
            IconName::WindowRestore
        } else {
            IconName::WindowMaximize
        };
        // Update indicator, left of the gear: a download glyph while an update
        // downloads / is ready / failed. Ready (with a blue-dot badge) and
        // Error open the confirm dialog on click; download progress is purely
        // informational. Replaces the old bottom-center banner, which overlapped
        // the compact AI chat bar.
        use crate::icons as ic;
        use crate::updater::UpdateState;
        let update_indicator: Option<AnyElement> = match &self.update_state {
            UpdateState::Ready { .. } | UpdateState::Error { .. } => {
                let failed = matches!(self.update_state, UpdateState::Error { .. });
                let tint = if failed {
                    color_u32(0xcf222e, 1.0)
                } else {
                    icon_color(false, cx)
                };
                Some(
                    div()
                        .id("upd-title")
                        .test_support()
                        .w(px(WIN_BTN_W))
                        .h_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .hover(|s| s.bg(theme.muted))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|this, _, window, cx| {
                            let weak = cx.weak_entity();
                            open_update_dialog(window, cx, &this.update_state, &weak);
                        }))
                        .child(
                            div()
                                .relative()
                                .w(px(ic::S))
                                .h(px(ic::S))
                                .child(ic::download(tint))
                                // Blue dot badge only for "ready to restart" —
                                // that's the state that needs the user's eye.
                                .when(!failed, |d| {
                                    d.child(
                                        div()
                                            .absolute()
                                            .top(px(0.0))
                                            .right(px(0.0))
                                            .w(px(7.0))
                                            .h(px(7.0))
                                            .rounded_full()
                                            .bg(theme.primary),
                                    )
                                }),
                        )
                        .into_any_element(),
                )
            }
            UpdateState::Downloading { fraction } => Some(
                div()
                    .w(px(112.0))
                    .h_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_center()
                    .gap_1()
                    .text_color(theme.muted_foreground)
                    .child(
                        div()
                            .w(px(ic::S))
                            .h(px(ic::S))
                            .child(ic::download(icon_color(false, cx))),
                    )
                    // gpui-kit's Progress draws the real bar; its `value` is
                    // 0..=100 (it clamps), while our fraction is 0..1.
                    .child(
                        Progress::new("upd-progress")
                            .value((*fraction * 100.0) as f32)
                            .w(px(56.0)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .child(format!("{}%", (*fraction * 100.0) as u32)),
                    )
                    .into_any_element(),
            ),
            _ => None,
        };
        // Settings gear, left of the minimize caption button: opens the
        // full-area settings page. Same size and neutral hover as the caption
        // buttons (no close-red); stops mouse-down propagation like they do so
        // the click never reaches the canvas.
        let gear = div()
            .id("win-settings")
            .test_support()
            .w(px(WIN_BTN_W))
            .h_full()
            .flex()
            .items_center()
            .justify_center()
            .text_color(theme.foreground)
            .hover(|s| s.bg(theme.muted))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|this, _, window, cx| this.open_settings(window, cx)))
            .child(Icon::new(IconName::Settings));
        div()
            .flex()
            .flex_row()
            .items_center()
            .h_full()
            .children(update_indicator)
            .child(gear)
            .child(window_control_button(
                "win-min",
                IconName::WindowMinimize,
                theme.muted,
                theme.foreground,
                |_, window, _| window.minimize_window(),
                cx,
            ))
            .child(window_control_button(
                "win-max",
                max_icon,
                theme.muted,
                theme.foreground,
                |_, window, _| crate::platform::toggle_maximize(window),
                cx,
            ))
            // Soft red hover (light tint bg + red icon) instead of a harsh
            // solid red square - still reads as the "close" button but is
            // gentler, and matches the gray hovers of the other two in
            // intensity. Palette follows GitHub's danger colors
            // (#ffebe9 / #cf222e).
            .child(window_control_button(
                "win-close",
                IconName::WindowClose,
                rgb(0xffebe9),
                rgb(0xcf222e),
                |_, _, cx| cx.quit(),
                cx,
            ))
    }

    fn apply_style_to_selection(
        &mut self,
        apply: impl Fn(&mut ElementStyle) + Copy,
        cx: &mut Context<Self>,
    ) {
        apply(&mut self.style);
        if !self.selection.is_empty() {
            self.history.record(&self.scene);
            for id in &self.selection {
                if let Some(el) = self.scene.get_mut(*id) {
                    apply(&mut el.style);
                    // Do NOT regenerate the seed: roughr (and our freedraw
                    // sinusoidal offset) use it to control jitter. Changing
                    // the color or stroke width should not alter the shape.
                }
            }
            self.mark_dirty();
        }
        cx.notify();
    }

    /// Apply a shape-only style change (stroke width, roughness). Targets
    /// the selection — or the containers when only bound labels are
    /// selected, so a shape can be restyled while its label is edited.
    fn apply_shape_style(
        &mut self,
        apply: impl Fn(&mut ElementStyle) + Copy,
        cx: &mut Context<Self>,
    ) {
        apply(&mut self.style);
        let targets = self.panel_shape_ids();
        if !targets.is_empty() {
            self.history.record(&self.scene);
            for id in &targets {
                if let Some(el) = self.scene.get_mut(*id) {
                    apply(&mut el.style);
                    // Seed preserved — see apply_style_to_selection.
                }
            }
            self.mark_dirty();
        }
        cx.notify();
    }

    /// Apply a change to the font_size of the text elements the style bar
    /// controls (selected text + labels of selected containers), then
    /// re-measure their bounds. Also updates the default for new text and
    /// the live editing session, so the change is visible while typing.
    fn apply_style_to_text(&mut self, apply: impl Fn(&mut f64), cx: &mut Context<Self>) {
        apply(&mut self.text_font_size);
        if let Some(ed) = &mut self.editing {
            apply(&mut ed.font_size);
        }
        let targets = self.panel_text_ids();
        if !targets.is_empty() {
            self.history.record(&self.scene);
            for id in targets {
                if let Some(el) = self.scene.get_mut(id) {
                    if let ElementKind::Text { font_size, .. } = &mut el.kind {
                        apply(font_size);
                        self.pending_measure.push(id);
                    }
                }
            }
            self.mark_dirty();
        }
        cx.notify();
    }

    /// Set the font family for new text, the live editing session, and any
    /// selected text elements that don't already use it.
    fn set_text_font(&mut self, family: &str, cx: &mut Context<Self>) {
        self.text_font_family = family.to_string();
        if let Some(ed) = &mut self.editing {
            ed.font_family = family.to_string();
        }
        // Only touch elements that actually change, so repeated clicks on
        // the active family don't pollute the undo history.
        let targets: Vec<ElementId> = self
            .panel_text_ids()
            .into_iter()
            .filter(|id| {
                self.scene.get(*id).is_some_and(
                    |e| matches!(&e.kind, ElementKind::Text { font_family, .. } if font_family != family),
                )
            })
            .collect();
        if !targets.is_empty() {
            self.history.record(&self.scene);
            for id in targets {
                if let Some(el) = self.scene.get_mut(id) {
                    if let ElementKind::Text { font_family, .. } = &mut el.kind {
                        *font_family = family.to_string();
                        self.pending_measure.push(id);
                    }
                }
            }
            self.mark_dirty();
        }
        cx.notify();
    }

    /// Set the horizontal alignment for new text, the live editing session,
    /// and the text elements the style bar controls (selected text plus
    /// labels of selected containers).
    fn set_text_align(&mut self, align: TextAlign, cx: &mut Context<Self>) {
        self.text_align = align;
        if let Some(ed) = &mut self.editing {
            ed.text_align = align;
        }
        let targets: Vec<ElementId> = self
            .panel_text_ids()
            .into_iter()
            .filter(|id| self.scene.get(*id).is_some_and(|e| e.text_align() != align))
            .collect();
        if !targets.is_empty() {
            self.history.record(&self.scene);
            for id in targets {
                if let Some(el) = self.scene.get_mut(id) {
                    if let ElementKind::Text { text_align, .. } = &mut el.kind {
                        *text_align = align;
                        // Re-measure repositions bound labels.
                        self.pending_measure.push(id);
                    }
                }
            }
            self.mark_dirty();
        }
        cx.notify();
    }

    /// The floating top toolbar, centred over the canvas between the side
    /// panels. Every button is described once (`toolbar_buttons`), so the bar
    /// can show as many as fit and hand the rest to a 「更多」 popover: with
    /// both panels open on a narrower window the strip between them is shorter
    /// than the bar, and a centred bar that does not fit loses its ends — the
    /// explorer toggle and the Select tool among them.
    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let weak = cx.weak_entity();
        let buttons = self.toolbar_buttons();
        let (keep, _) = toolbar_layout(self.toolbar_available(), &buttons);
        let mut bar = floating_toolbar("board-toolbar", cx);
        for (i, button) in buttons.iter().enumerate() {
            if i == keep {
                // Everything from here on is in the popover.
                if i > 0 {
                    bar = bar.content(bar_divider());
                }
                bar = bar.content(self.more_popover(&buttons[keep..], cx));
                break;
            }
            if i > 0 && button.sep_before {
                bar = bar.content(bar_divider());
            }
            let action = button.action.clone();
            let weak_click = weak.clone();
            bar = bar.child(toolbar_button(button, cx).on_click(move |_, window, cx| {
                weak_click
                    .update(cx, |this, cx| action(this, window, cx))
                    .ok();
            }));
        }

        // Center the toolbar over the *canvas* area. When the AI panel (which
        // docks to the right) is open, exclude its current width from the
        // centering region so the toolbar stays visually centered in the
        // remaining drawable space instead of drifting toward the panel. The
        // left explorer panel shifts the canvas the same way on the left.
        let panel_width = self.ai_panel_width();
        let panel_open = self.ai_panel.is_some();

        div()
            .absolute()
            .top(px(TOOLBAR_TOP))
            .left_0()
            .when(self.explorer_open, |d| d.left(px(Self::EXPLORER_W)))
            .when(panel_open, |d| d.right(px(panel_width)))
            .when(!panel_open, |d| d.right_0())
            .flex()
            .justify_center()
            .child(shielded(bar))
    }

    /// The width the toolbar has between the side panels. Unknown (infinite)
    /// on the first frame, before the canvas has been laid out.
    fn toolbar_available(&self) -> f32 {
        let window = f32::from(self.canvas_bounds.origin.x + self.canvas_bounds.size.width);
        if window <= 1.0 {
            return f32::INFINITY;
        }
        let left = if self.explorer_open {
            Self::EXPLORER_W
        } else {
            0.0
        };
        let panel = if self.ai_panel.is_some() {
            self.ai_panel_width()
        } else {
            0.0
        };
        (window - left - panel).max(0.0)
    }

    /// The toolbar's buttons, left to right: which tool or command each one
    /// stands for, and whether a divider stands in front of it.
    fn toolbar_buttons(&self) -> Vec<ToolBarButton> {
        use crate::icons as ic;
        // (tool enum, label, key hint, icon factory) — keys mirror main.rs.
        let tools: [(
            ActiveTool,
            &'static str,
            &'static dyn gpui::Action,
            fn(Hsla) -> gpui::AnyElement,
        ); 10] = [
            (ActiveTool::Select, "选择", &SelectTool, |c| {
                ic::select(c).into_any_element()
            }),
            (ActiveTool::Hand, "抓手", &HandTool, |c| {
                ic::hand(c).into_any_element()
            }),
            (ActiveTool::Rectangle, "矩形", &RectTool, |c| {
                ic::rectangle(c).into_any_element()
            }),
            (ActiveTool::Diamond, "菱形", &DiamondTool, |c| {
                ic::diamond(c).into_any_element()
            }),
            (ActiveTool::Ellipse, "椭圆", &EllipseTool, |c| {
                ic::ellipse(c).into_any_element()
            }),
            (ActiveTool::Arrow, "箭头", &ArrowTool, |c| {
                ic::arrow(c).into_any_element()
            }),
            (ActiveTool::Line, "直线", &LineTool, |c| {
                ic::line(c).into_any_element()
            }),
            (ActiveTool::Pen, "画笔", &PenTool, |c| {
                ic::pen(c).into_any_element()
            }),
            (ActiveTool::Text, "文本", &TextTool, |c| {
                ic::text(c).into_any_element()
            }),
            (ActiveTool::Eraser, "橡皮", &EraserTool, |c| {
                ic::eraser(c).into_any_element()
            }),
        ];

        // 白板（目录面板）开关居首：面板停靠在左侧，开关放工具栏最左端；
        // 面板打开后工具栏整体右移，按钮恰好贴着面板右缘。
        let explorer_active = self.explorer_open;
        let mut out = vec![ToolBarButton {
            id: "白板".into(),
            label: "目录面板",
            binding: Some(ToolBarBinding {
                action: &ToggleExplorer,
                context: BOARD_KEYS,
            }),
            active: explorer_active,
            sep_before: false,
            icon: |c| ic::explorer(c).into_any_element(),
            action: Rc::new(|this, _, cx| this.toggle_explorer(cx)),
        }];
        // Whether a modifier is held that would trigger a temporary gesture —
        // used to highlight Hand (Ctrl) / Pen (Shift) even before the button is
        // pressed, for immediate visual feedback. Ignored while editing text.
        let ctrl_held =
            (self.modifiers.control || self.modifiers.platform) && self.editing.is_none();
        let shift_held = self.modifiers.shift && self.editing.is_none();
        let mut first_tool = true;
        for (tool, label, action, icon) in tools {
            // Highlight the tool matching a live gesture: while Ctrl-drag pans
            // (Hand) or Shift-drag sketches (Pen), the current tool is unchanged
            // but those tools should look active. Also highlight on the modifier
            // being merely held, before the drag starts.
            let active = self.tool == tool
                || ((self.temp_pan || (ctrl_held && matches!(self.drag, DragState::Idle)))
                    && tool == ActiveTool::Hand)
                || ((self.temp_pen || (shift_held && matches!(self.drag, DragState::Idle)))
                    && tool == ActiveTool::Pen);
            out.push(ToolBarButton {
                id: gpui::ElementId::Name(label.into()),
                label,
                binding: Some(ToolBarBinding {
                    action,
                    context: BOARD_KEYS,
                }),
                active,
                // A divider sets the tools off from the explorer toggle.
                sep_before: std::mem::take(&mut first_tool),
                icon,
                action: Rc::new(move |this, window, cx| this.set_tool(tool, window, cx)),
            });
        }

        // 插入图片（非工具：点击弹出文件对话框，图片作为元素嵌入画布）。
        out.push(ToolBarButton {
            id: "图片".into(),
            label: "插入图片",
            binding: Some(ToolBarBinding {
                action: &InsertImage,
                context: BOARD_KEYS,
            }),
            active: false,
            sep_before: false,
            icon: |c| ic::image(c).into_any_element(),
            action: Rc::new(|this, window, cx| this.insert_image_via_dialog(window, cx)),
        });
        // 插入位图画布（非工具：放置一块可水彩/飞白绘画的光栅画板）。
        out.push(ToolBarButton {
            id: "画布".into(),
            label: "插入位图画布",
            binding: None,
            active: false,
            sep_before: false,
            icon: |c| ic::canvas_board(c).into_any_element(),
            action: Rc::new(|this, _, cx| this.insert_canvas(cx)),
        });
        out.push(ToolBarButton {
            id: "撤销".into(),
            label: "撤销",
            binding: Some(ToolBarBinding {
                action: &Undo,
                context: BOARD_KEYS,
            }),
            active: false,
            sep_before: true,
            icon: |c| ic::undo(c).into_any_element(),
            action: Rc::new(|this, window, cx| this.undo(window, cx)),
        });
        out.push(ToolBarButton {
            id: "重做".into(),
            label: "重做",
            binding: Some(ToolBarBinding {
                action: &Redo,
                context: BOARD_KEYS,
            }),
            active: false,
            sep_before: false,
            icon: |c| ic::redo(c).into_any_element(),
            action: Rc::new(|this, window, cx| this.redo(window, cx)),
        });
        out.push(ToolBarButton {
            id: "保存".into(),
            label: "保存",
            binding: Some(ToolBarBinding {
                action: &SaveScene,
                context: BOARD_KEYS,
            }),
            active: false,
            sep_before: true,
            icon: |c| ic::save(c).into_any_element(),
            action: Rc::new(|this, _, cx| this.save(cx)),
        });
        out.push(ToolBarButton {
            id: "打开".into(),
            label: "打开场景",
            binding: Some(ToolBarBinding {
                action: &OpenScene,
                context: BOARD_KEYS,
            }),
            active: false,
            sep_before: false,
            icon: |c| ic::open(c).into_any_element(),
            action: Rc::new(|this, window, cx| this.open(window, cx)),
        });
        out.push(ToolBarButton {
            id: "AI".into(),
            label: "AI无界",
            binding: Some(ToolBarBinding {
                action: &ToggleAi,
                context: BOARD_KEYS,
            }),
            active: self.ai_panel.is_some(),
            sep_before: false,
            icon: |c| ic::ai(c).into_any_element(),
            action: Rc::new(|this, window, cx| this.toggle_ai_panel(window, cx)),
        });
        out
    }

    /// The toolbar's 「更多」 popover: the kit `Popover` hanging from the
    /// 「更多」 button, listing the buttons that did not fit on the bar. Each
    /// row is a kit `Button` with the button's glyph, label and — read from
    /// the action's real key binding — its shortcut.
    fn more_popover(&self, rest: &[ToolBarButton], cx: &mut Context<Self>) -> Popover {
        let weak = cx.weak_entity();
        let rest: Vec<ToolBarButton> = rest.to_vec();
        let trigger = bar_icon_button(
            "更多",
            self.toolbar_more_open,
            Icon::new(gpui_kit_assets::IconName::Ellipsis),
            cx,
        )
        .aria_expanded(self.toolbar_more_open)
        .tooltip("更多");
        Popover::new("toolbar-more")
            .trigger(trigger)
            .anchor(Anchor::TopRight)
            .offset(px(4.0))
            .open(self.toolbar_more_open)
            .on_open_change({
                let weak = weak.clone();
                move |open, _, cx| {
                    weak.update(cx, |this, cx| {
                        this.toolbar_more_open = *open;
                        cx.notify();
                    })
                    .ok();
                }
            })
            .content(move |_, window, cx| {
                let mut rows = v_flex().gap_0p5().p_1().w(px(TOOLBAR_MORE_W));
                for button in &rest {
                    let action = button.action.clone();
                    let weak_row = weak.clone();
                    let mut row = Button::new(SharedString::from(format!(
                        "toolbar-more::{}",
                        button.label
                    )))
                    .ghost()
                    .w_full()
                    .justify_start()
                    .gap_2()
                    .child(
                        div()
                            .w(px(crate::icons::S))
                            .flex()
                            .justify_center()
                            .child((button.icon)(icon_color(button.active, cx))),
                    )
                    .child(button.label);
                    if let Some(binding) = button.binding {
                        if let Some(kbd) =
                            Kbd::binding_for_action(binding.action, Some(binding.context), window)
                        {
                            row = row.child(div().flex_1()).child(kbd);
                        }
                    }
                    if button.active {
                        row = row.selected(true);
                    }
                    rows = rows.child(row.on_click(move |_, window, cx| {
                        weak_row
                            .update(cx, |this, cx| {
                                this.toolbar_more_open = false;
                                action(this, window, cx);
                                cx.notify();
                            })
                            .ok();
                    }));
                }
                rows
            })
    }

    /// The fill style shared by every selected element, when the selection is
    /// non-empty and uniform. None = mixed selection or nothing selected —
    /// the style bar falls back to the board's last-used preset.
    fn selection_fill_style(&self) -> Option<crate::scene::FillStyle> {
        if self.selection.is_empty() {
            return None;
        }
        let mut it = self
            .selection
            .iter()
            .filter_map(|id| self.scene.get(*id).map(|el| el.style.fill_style));
        let first = it.next()?;
        it.all(|fs| fs == first).then_some(first)
    }

    fn render_style_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = crate::theme::chrome(cx);
        let weak = cx.weak_entity();
        let text_tool = self.tool == ActiveTool::Text;
        let show = self.tool.is_drawing() || text_tool || !self.selection.is_empty();
        // Text options show when: the Text tool is active, a container tool
        // is active (presetting the label style before drawing), the
        // selection is only text, or a single container is selected (they
        // then apply to its bound label, or the defaults for a future one).
        let only_text = !self.selection.is_empty()
            && self
                .selection
                .iter()
                .all(|id| self.scene.get(*id).is_some_and(|e| e.is_text()));
        let container_tool = matches!(
            self.tool,
            ActiveTool::Rectangle | ActiveTool::Ellipse | ActiveTool::Diamond
        );
        let single_container = self.selection.len() == 1
            && self
                .scene
                .get(self.selection[0])
                .is_some_and(|e| e.is_container());
        let show_text_options = text_tool || container_tool || only_text || single_container;
        // Shape options hide in text-only contexts — except when the
        // selected text is bound label(s): then they apply to the container,
        // so a shape shows *all* options even while its label is edited.
        let bound_labels_only = !self.selection.is_empty()
            && self.selection.iter().all(|id| {
                self.scene.get(*id).is_some_and(|e| {
                    e.container_id()
                        .is_some_and(|cid| self.scene.get(cid).is_some())
                })
            });
        let show_shape_options = (!text_tool && !only_text) || bound_labels_only;

        // Background fill only applies to closed shapes (rectangle/ellipse/
        // diamond). Lines, arrows and freedraw strokes are open polylines
        // with no fillable interior, so hide the background-color row when
        // the selection (or active tool) is purely linear.
        let linear_tool = matches!(
            self.tool,
            ActiveTool::Arrow | ActiveTool::Line | ActiveTool::Pen
        );
        let linear_sel = !self.selection.is_empty()
            && self
                .selection
                .iter()
                .filter_map(|id| self.scene.get(*id))
                .all(|e| {
                    matches!(
                        e.kind,
                        ElementKind::Line { .. }
                            | ElementKind::Arrow { .. }
                            | ElementKind::Freedraw { .. }
                    )
                });
        // When bound labels are selected, the shape targets are their
        // containers — check those instead.
        let linear_targets = if bound_labels_only {
            self.panel_shape_ids()
                .iter()
                .filter_map(|id| self.scene.get(*id))
                .all(|e| matches!(e.kind, ElementKind::Line { .. } | ElementKind::Arrow { .. }))
        } else {
            linear_sel
        };
        let show_background =
            show_shape_options && !(linear_tool && self.selection.is_empty()) && !linear_targets;
        let _ = linear_sel; // used via linear_targets when applicable

        let mut bar = floating_card(cx).flex_col().items_start().gap_2().p_2();

        // Stroke colors. Leading 无 swatch = no stroke (borderless shapes);
        // hidden for pure-text selections where stroke IS the text color.
        let mut row = div().flex().flex_row().gap_1();
        if !only_text {
            let weak = weak.clone();
            let no_stroke = self.style.stroke_none;
            let mut swatch = div()
                .id("stroke-none")
                .size_5()
                .rounded_sm()
                .bg(theme.popover)
                .border_1()
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .child(crate::icons::no_fill(color_u32(0x999999, 1.0)));
            swatch = if no_stroke {
                swatch.border_color(rgb(SELECTION_COLOR)).border_2()
            } else {
                swatch.border_color(theme.border)
            };
            row = row.child(swatch.on_click(move |_, _, cx| {
                weak.update(cx, |this, cx| {
                    this.apply_style_to_selection(|s| s.stroke_none = true, cx)
                })
                .ok();
            }));
        }
        for color in STROKE_COLORS {
            let weak = weak.clone();
            let active = !self.style.stroke_none && self.style.stroke == color;
            let mut swatch = div()
                .id(gpui::ElementId::named_usize("stroke", color as usize))
                .size_5()
                .rounded_sm()
                .bg(rgb(color))
                .border_1()
                .cursor_pointer();
            swatch = if active {
                swatch.border_color(rgb(SELECTION_COLOR)).border_2()
            } else {
                swatch.border_color(theme.border)
            };
            row = row.child(swatch.on_click(move |_, _, cx| {
                weak.update(cx, |this, cx| {
                    this.apply_style_to_selection(
                        |s| {
                            s.stroke = color;
                            s.stroke_none = false;
                        },
                        cx,
                    )
                })
                .ok();
            }));
        }
        bar = bar.child(row);

        // Background colors — hidden for linear elements (lines/arrows/pen)
        // which have no fillable interior.
        if show_background {
            let mut row = div().flex().flex_row().gap_1();
            for (ix, color) in BG_COLORS.iter().enumerate() {
                let weak = weak.clone();
                let color = *color;
                let active = self.style.background == color;
                let mut swatch = div()
                    .id(gpui::ElementId::named_usize("bg", ix))
                    .size_5()
                    .rounded_sm()
                    .border_1()
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_xs();
                swatch = match color {
                    Some(c) => swatch.bg(rgb(c)).child(""),
                    None => swatch
                        .bg(theme.popover)
                        .child(crate::icons::no_fill(color_u32(0x999999, 1.0))),
                };
                swatch = if active {
                    swatch.border_color(rgb(SELECTION_COLOR)).border_2()
                } else {
                    swatch.border_color(theme.border)
                };
                row = row.child(swatch.on_click(move |_, _, cx| {
                    weak.update(cx, |this, cx| {
                        this.apply_style_to_selection(|s| s.background = color, cx)
                    })
                    .ok();
                }));
            }
            bar = bar.child(row);
        }

        // 填充样式：排线（hachure 手绘线）/ 密排（近乎实心）/ 实心
        // （色块）。选中或预设均可切换，作用于 shape 的 background 填充。
        // 高亮跟随**所选形状**的实际填充（整组一致时），没有选择时才
        // 回退到"最近使用"的预设样式。
        // 填充样式只对有可填充内部的形状生效。开放折线（线/箭头/笔迹）
        // 渲染不出任何填充，与背景色行同条件隐藏，避免「点了没反应」。
        if show_background {
            let mut group = ToggleGroup::new("fill-style").single().outline().gap_1();
            let active_fill = self.selection_fill_style().unwrap_or(self.style.fill_style);
            for (ix, (label, fs)) in FILL_STYLES.into_iter().enumerate() {
                group = group.child(
                    Toggle::new(gpui::ElementId::named_usize("fill-style", ix))
                        .xsmall()
                        .label(label)
                        .tooltip(fill_style_name(fs))
                        .checked(active_fill == fs),
                );
            }
            bar = bar.child(group.on_click({
                let weak = weak.clone();
                move |next, _, cx| {
                    if let Some(ix) = picked(next) {
                        let fs = FILL_STYLES[ix].1;
                        weak.update(cx, |this, cx| {
                            this.apply_style_to_selection(|s| apply_fill_style(s, fs), cx)
                        })
                        .ok();
                    }
                }
            }));
        }

        // 笔刷（钢笔/铅笔/飞白）只作用于手绘笔迹（Freedraw）：钢笔 =
        // 实心墨迹、铅笔 = 颗粒细线、飞白 = 断续干笔。对文字和形状
        // 无效，所以只在画笔工具激活（作为后续笔迹预设）或选中了
        // 笔迹时显示，避免选中文字时点了没反应的困惑。
        let stroke_sel = !self.selection.is_empty()
            && self.selection.iter().any(|id| {
                self.scene
                    .get(*id)
                    .is_some_and(|e| matches!(e.kind, ElementKind::Freedraw { .. }))
            });
        if matches!(self.tool, ActiveTool::Pen) || stroke_sel {
            let mut group = ToggleGroup::new("brush").single().outline().gap_1();
            for (ix, (label, br)) in BRUSHES.into_iter().enumerate() {
                group = group.child(
                    Toggle::new(gpui::ElementId::named_usize("brush", ix))
                        .xsmall()
                        .px_1p5()
                        .label(label)
                        .tooltip(brush_hint(br))
                        .checked(self.style.brush == br),
                );
            }
            bar = bar.child(group.on_click({
                let weak = weak.clone();
                move |next, _, cx| {
                    if let Some(ix) = picked(next) {
                        let br = BRUSHES[ix].1;
                        weak.update(cx, |this, cx| {
                            this.apply_style_to_selection(|s| s.brush = br, cx)
                        })
                        .ok();
                    }
                }
            }));
        }

        // 位图画布笔刷（水彩/钢笔/飞白）：像素级笔刷，只作用于画进
        // 位图画布的笔迹（下一个笔画进画布时生效）。水彩 = 半透明
        // 分层晕染 + 边缘沉色，飞白 = 干笔断续颗粒。选中画布时显示
        // （插入画布后自动选中，立刻可挑笔刷）。
        let canvas_sel = !self.selection.is_empty()
            && self.selection.iter().any(|id| {
                self.scene
                    .get(*id)
                    .is_some_and(|e| matches!(e.kind, ElementKind::Canvas { .. }))
            });
        if canvas_sel {
            let mut group = ToggleGroup::new("canvas-brush").single().outline().gap_1();
            for (ix, (label, br)) in CANVAS_BRUSHES.into_iter().enumerate() {
                group = group.child(
                    Toggle::new(gpui::ElementId::named_usize("canvas-brush", ix))
                        .xsmall()
                        .px_1p5()
                        .label(label)
                        .tooltip(match br {
                            CanvasBrush::Watercolor => "水彩：分层晕染",
                            CanvasBrush::Ink => "钢笔：实心墨迹",
                            CanvasBrush::DryBrush => "飞白：断续干笔",
                        })
                        .checked(self.canvas_brush == br),
                );
            }
            bar = bar.child(group.on_click({
                let weak = weak.clone();
                move |next, _, cx| {
                    if let Some(ix) = picked(next) {
                        let br = CANVAS_BRUSHES[ix].1;
                        weak.update(cx, |this, cx| {
                            this.canvas_brush = br;
                            cx.notify();
                        })
                        .ok();
                    }
                }
            }));
        }

        // Text options: font size presets + font family + alignment, shown
        // as glyph icons. With no selection (Text tool active) the buttons
        // reflect and change the defaults applied to newly created text;
        // with a container selected they apply to its bound label.
        if show_text_options {
            use crate::icons as ic;
            // The text the buttons act on: selected text + labels of
            // selected containers.
            let panel_ids = self.panel_text_ids();
            // Current font size: first target text element, else the
            // default for new text. Dragged/resized text can have any size,
            // so highlight the *closest* preset rather than exact matches.
            let current_size = panel_ids
                .iter()
                .filter_map(|id| self.scene.get(*id))
                .find_map(|e| match &e.kind {
                    ElementKind::Text { font_size, .. } => Some(*font_size),
                    _ => None,
                })
                .unwrap_or(self.text_font_size);
            let nearest_size = TEXT_SIZES
                .iter()
                .map(|(s, _)| *s)
                .min_by(|a, b| {
                    (a - current_size)
                        .abs()
                        .partial_cmp(&(b - current_size).abs())
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .unwrap_or(self.text_font_size);
            let mut group = ToggleGroup::new("fs").single().gap_1();
            for (ix, (size, glyph_px)) in TEXT_SIZES.iter().enumerate() {
                let active = (size - nearest_size).abs() < 1e-6;
                group = group.child(
                    Toggle::new(gpui::ElementId::named_usize("fs", ix))
                        .small()
                        .tooltip(format!("字号 {size}"))
                        .checked(active)
                        .child(option_glyph(*glyph_px, "A", None)),
                );
            }
            bar = bar.child(group.on_click({
                let weak = weak.clone();
                move |next, _, cx| {
                    if let Some(ix) = picked(next) {
                        let size = TEXT_SIZES[ix].0;
                        weak.update(cx, |this, cx| this.apply_style_to_text(|fs| *fs = size, cx))
                            .ok();
                    }
                }
            }));

            // Font family: handwritten vs regular, each button previewed in
            // its own font.
            let family_active = |family: &str| {
                if panel_ids.is_empty() {
                    self.text_font_family == family
                } else {
                    panel_ids
                        .iter()
                        .filter_map(|id| self.scene.get(*id))
                        .any(|e| e.font_family() == family)
                }
            };
            let mut group = ToggleGroup::new("ff").single().gap_1();
            for (ix, (family, hint)) in FONT_FAMILIES.into_iter().enumerate() {
                let active = family_active(family);
                group = group.child(
                    Toggle::new(gpui::ElementId::named_usize("ff", ix))
                        .small()
                        .tooltip(hint)
                        .checked(active)
                        .child(option_glyph(15.0, "Aa", Some(family))),
                );
            }
            bar = bar.child(group.on_click({
                let weak = weak.clone();
                move |next, _, cx| {
                    if let Some(ix) = picked(next) {
                        let family = FONT_FAMILIES[ix].0;
                        weak.update(cx, |this, cx| this.set_text_font(family, cx))
                            .ok();
                    }
                }
            }));

            // Alignment: left / center / right.
            let align_active = |a: TextAlign| {
                if panel_ids.is_empty() {
                    self.text_align == a
                } else {
                    panel_ids
                        .iter()
                        .filter_map(|id| self.scene.get(*id))
                        .any(|e| e.text_align() == a)
                }
            };
            let mut group = ToggleGroup::new("al").single().gap_1();
            for (ix, (a, hint)) in ALIGNMENTS.into_iter().enumerate() {
                let active = align_active(a);
                group = group.child(
                    Toggle::new(gpui::ElementId::named_usize("al", ix))
                        .xsmall()
                        .tooltip(hint)
                        .checked(active)
                        .child(option_icon(ic::align_icon(icon_color(active, cx), a))),
                );
            }
            bar = bar.child(group.on_click({
                let weak = weak.clone();
                move |next, _, cx| {
                    if let Some(ix) = picked(next) {
                        let a = ALIGNMENTS[ix].0;
                        weak.update(cx, |this, cx| this.set_text_align(a, cx)).ok();
                    }
                }
            }));
        }

        // Stroke width (shapes only): three lines of increasing thickness.
        if show_shape_options {
            use crate::icons as ic;
            let mut group = ToggleGroup::new("sw").single().gap_1();
            for (width, px_w) in STROKE_WIDTHS {
                let active = (self.style.stroke_width - width).abs() < 1e-6;
                group = group.child(
                    Toggle::new(gpui::ElementId::named_usize("sw", width as usize))
                        .xsmall()
                        .tooltip(format!("线宽 {width}"))
                        .checked(active)
                        .child(option_icon(ic::stroke_width_icon(
                            icon_color(active, cx),
                            px_w,
                        ))),
                );
            }
            bar = bar.child(group.on_click({
                let weak = weak.clone();
                move |next, _, cx| {
                    if let Some(ix) = picked(next) {
                        let width = STROKE_WIDTHS[ix].0;
                        weak.update(cx, |this, cx| {
                            this.apply_shape_style(|s| s.stroke_width = width, cx)
                        })
                        .ok();
                    }
                }
            }));

            // 笔锋 (ink taper): only for the Pen tool — it controls the
            // variable-width effect on new freehand strokes. Existing tapered
            // strokes keep their baked widths.
            if matches!(self.tool, ActiveTool::Pen) {
                bar = bar.child(
                    Toggle::new(gpui::ElementId::named_usize("pt", 0))
                        .xsmall()
                        .tooltip("笔锋：起收笔变细")
                        .checked(self.pen_taper)
                        .child(option_icon(ic::taper_icon(icon_color(self.pen_taper, cx))))
                        .on_click({
                            let weak = weak.clone();
                            move |on, _, cx| {
                                weak.update(cx, |this, cx| {
                                    this.pen_taper = *on;
                                    cx.notify();
                                })
                                .ok();
                            }
                        }),
                );
            }

            // Roughness (shapes only): three lines of increasing wobble.
            let mut group = ToggleGroup::new("rg").single().gap_1();
            for (roughness, hint) in ROUGHNESS_OPTIONS {
                let active = (self.style.roughness - roughness).abs() < 1e-6;
                group = group.child(
                    Toggle::new(gpui::ElementId::named_usize(
                        "rg",
                        roughness.to_bits() as usize,
                    ))
                    .xsmall()
                    .tooltip(hint)
                    .checked(active)
                    .child(option_icon(ic::roughness_icon(
                        icon_color(active, cx),
                        roughness,
                    ))),
                );
            }
            bar = bar.child(group.on_click({
                let weak = weak.clone();
                move |next, _, cx| {
                    if let Some(ix) = picked(next) {
                        let roughness = ROUGHNESS_OPTIONS[ix].0;
                        weak.update(cx, |this, cx| {
                            this.apply_shape_style(|s| s.roughness = roughness, cx)
                        })
                        .ok();
                    }
                }
            }));
        }

        // Line type (straight/curved): only in linear contexts — the
        // Arrow/Line tool is active (presetting the default for new
        // elements) or the selection contains a line/arrow.
        let line_context = matches!(self.tool, ActiveTool::Arrow | ActiveTool::Line)
            || self.selection.iter().any(|id| {
                self.scene.get(*id).is_some_and(|e| {
                    matches!(e.kind, ElementKind::Line { .. } | ElementKind::Arrow { .. })
                })
            });
        if show_shape_options && line_context {
            use crate::icons as ic;
            // Current value: the first selected line/arrow's, else the
            // default applied to new elements.
            let current = self
                .selection
                .iter()
                .filter_map(|id| self.scene.get(*id))
                .find(|e| matches!(e.kind, ElementKind::Line { .. } | ElementKind::Arrow { .. }))
                .map(|e| e.style.line_type)
                .unwrap_or(self.style.line_type);
            let mut group = ToggleGroup::new("lt").single().gap_1();
            for (ix, (lt, hint)) in LINE_TYPES.into_iter().enumerate() {
                let active = current == lt;
                group = group.child(
                    Toggle::new(gpui::ElementId::named_usize("lt", ix))
                        .xsmall()
                        .tooltip(hint)
                        .checked(active)
                        .child(option_icon(ic::line_type_icon(icon_color(active, cx), lt))),
                );
            }
            bar = bar.child(group.on_click({
                let weak = weak.clone();
                move |next, _, cx| {
                    if let Some(ix) = picked(next) {
                        let lt = LINE_TYPES[ix].0;
                        weak.update(cx, |this, cx| {
                            this.apply_shape_style(|s| s.line_type = lt, cx)
                        })
                        .ok();
                    }
                }
            }));
        }

        let wrapper = div()
            .absolute()
            .left_3()
            // Keep the style bar clear of the left explorer panel.
            .when(self.explorer_open, |d| d.left(px(Self::EXPLORER_W + 12.0)))
            .top_24()
            .flex()
            .when(show, |d| d.child(bar));
        wrapper
    }

    /// A floating read-only info card (top-right) that shows the selected
    /// element's type, short id, position/size, and text. Only renders when
    /// exactly one element is selected. Avoids the AI panel when it's open.
    fn render_element_info(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = crate::theme::chrome(cx);
        // Show only for a single selection.
        let el_ref = if self.selection.len() == 1 {
            self.scene.get(self.selection[0])
        } else {
            None
        };
        let panel_open = self.ai_panel.is_some();
        let panel_width = self.ai_panel_width();
        let el_ref = match el_ref {
            Some(e) => e,
            None => return div().absolute().top_3().into_any_element(),
        };
        // Build a human-readable type label.
        let kind_label = match &el_ref.kind {
            ElementKind::Rectangle => "矩形",
            ElementKind::Ellipse => "椭圆",
            ElementKind::Diamond => "菱形",
            ElementKind::Arrow { .. } => "箭头",
            ElementKind::Line { .. } => "直线",
            ElementKind::Text { .. } => "文本",
            ElementKind::Freedraw { .. } => "手绘",
            ElementKind::Polygon { .. } => "多边形",
            ElementKind::Image { .. } => "图片",
            ElementKind::Canvas { .. } => "位图画布",
        };
        let short_id = &el_ref.id.to_string()[..8];
        let b = &el_ref.bounds;
        let pos_text = format!("({:.0}, {:.0})", b.x, b.y);
        let size_text = format!("{:.0} × {:.0}", b.w, b.h);
        let text_content = el_ref.text().map(|t| t.to_string());

        let mut card = div()
            .absolute()
            .top_3()
            .flex()
            .flex_col()
            .gap_0p5()
            .px_3()
            .py_2()
            .bg(theme.popover)
            .border_1()
            .border_color(theme.border)
            .rounded_lg()
            .shadow_lg()
            .text_xs()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .items_center()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(kind_label))
                    .child(
                        div()
                            .id("element-info-id")
                            .test_support()
                            .text_color(theme.muted_foreground)
                            .cursor_pointer()
                            .hover(|s| s.text_color(theme.primary))
                            .child(format!("#{short_id} 📋"))
                            .on_click({
                                let full_id = el_ref.id.to_string();
                                move |_, _, cx| {
                                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                        full_id.clone(),
                                    ));
                                }
                            }),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_3()
                    .text_color(theme.muted_foreground)
                    .child(div().child(pos_text))
                    .child(div().child(size_text)),
            );
        if let Some(t) = text_content {
            card = card.child(
                div()
                    .text_color(theme.foreground)
                    .child(format!("文字: {t}")),
            );
        }
        // Position: right-aligned, but avoid the AI panel.
        if panel_open {
            card = card.right(px(panel_width + 12.0));
        } else {
            card = card.right_3();
        }
        card.into_any_element()
    }

    /// The right-click menu's layer: the kit `PopupMenu` anchored at the
    /// cursor, over a shield that keeps a wheel turn from zooming the canvas
    /// behind it. A click outside the menu closes it and still lands on what
    /// it was aimed at.
    fn render_context_menu(&self, window: &Window) -> Option<AnyElement> {
        let menu = self.context_menu_view.clone()?;
        let position = self.context_menu.as_ref()?.position;
        Some(
            deferred(
                anchored()
                    .child(
                        div()
                            .w(window.bounds().size.width)
                            .h(window.bounds().size.height)
                            .on_scroll(|_, _, cx| cx.stop_propagation()),
                    )
                    .child(
                        anchored()
                            .position(position)
                            .snap_to_window_with_margin(px(8.))
                            .child(menu),
                    ),
            )
            // `layer_priority` resolves the priority against the dialog layer
            // the host is laid out in (gpui-base 1.1). The board is the
            // window's root, so this is the plain popup priority.
            .with_priority(gpui_base::layer_priority(gpui_base::POPUP_PRIORITY))
            .into_any_element(),
        )
    }

    /// The Windows title strip: the in-app menu bar on the left, caption
    /// buttons on the right, on the kit's `TitleBar` frame.
    ///
    /// The strip itself is the window-drag surface. Because the window is
    /// opened with `appears_transparent: true`, the OS draws no caption area.
    /// `AppMenuBar`'s menu buttons call `prevent_default` + `stop_propagation`
    /// on mouse-down, so clicking a menu never starts a drag while the space
    /// around the menus still does.
    fn render_title_bar(&self, window: &Window, cx: &mut Context<Self>) -> TitleBar {
        let theme = crate::theme::chrome(cx);
        TitleBar::new()
            // The caption buttons are ours (`window_controls`): the kit's go
            // through the non-client hit test, which the board's root
            // mouse-down pre-empts, so they would never fire.
            .window_controls(false)
            .h(px(MENU_BAR_HEIGHT))
            // The menu bar starts at the window's edge, as it always has,
            // not at the kit's inset.
            .pl_0()
            .bg(theme.popover)
            .border_color(theme.border)
            .child(self.title_bar_content(window, cx))
    }

    /// What the title bar carries, and the drag itself. The kit bar moves the
    /// window through the OS move loop; that loop is off-limits here (see
    /// `platform::begin_window_drag`), so this child takes the press before
    /// the bar's own handlers see it and moves the window by hand.
    fn title_bar_content(&self, window: &Window, cx: &mut Context<Self>) -> Stateful<Div> {
        div()
            .id("app-title-bar")
            .flex_1()
            .h_full()
            .flex()
            .flex_row()
            .items_center()
            // The bar inherits the canvas tool cursor (crosshair/ibeam/...)
            // from the board's outer div otherwise; force the normal arrow.
            .cursor(CursorStyle::Arrow)
            // Caption drag, synthesized as an `HTCAPTION` non-client click:
            // `window_control_area(Drag)` depends on a current `mouse_hit_test`
            // that is often stale at click time, so the hit would fall back to
            // `HTCLIENT` and nothing would drag. Stopping propagation keeps the
            // board's `on_left_down` from also firing.
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                crate::platform::begin_window_drag(window);
                cx.stop_propagation();
            })
            .on_mouse_move(|event: &MouseMoveEvent, window, cx| {
                if event.pressed_button == Some(MouseButton::Left) {
                    crate::platform::move_window_drag(window);
                    cx.stop_propagation();
                }
            })
            .on_mouse_up(MouseButton::Left, |_, window, cx| {
                crate::platform::end_window_drag(window);
                cx.stop_propagation();
            })
            // A double-click on the bar's empty space toggles maximize. The
            // menu and caption buttons stop their own mouse-down, so a press
            // on one of them never becomes a click here.
            .on_click(|event, window, _| {
                if event.click_count() >= 2 {
                    crate::platform::toggle_maximize(window);
                }
            })
            // `AppMenuBar` renders `size_full()`, so it needs a flex slot; the
            // caption buttons stay pinned to the right.
            .child(div().flex_1().h_full().child(self.app_menu_bar.clone()))
            .child(self.window_controls(window, cx))
    }

    fn render_zoom_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = crate::theme::chrome(cx);
        use crate::icons as ic;
        let weak = cx.weak_entity();
        let percent = format!("{:.0}%", self.camera.zoom * 100.0);

        let weak_out = weak.clone();
        let weak_in = weak.clone();
        let weak_reset = weak.clone();
        let weak_fit = weak.clone();
        let weak_grid = weak.clone();
        let grid_on = self.show_grid;

        // Dock above/below the AI panel rather than under it: when the panel
        // is open, push the zoom bar to the left of it so it stays visible.
        // Uses the panel's *current* (possibly user-resized) width.
        // `right_3` = 12px inset either way.
        const INSET: f32 = 12.0;
        let panel_width = self.ai_panel_width();
        let panel_open = self.ai_panel.is_some();
        let weak_tex = weak.clone();
        let tex_label = match self.canvas_texture {
            Some(PaperTexture::Grain) => "水彩",
            Some(PaperTexture::Kraft) => "牛皮",
            Some(PaperTexture::Chalkboard) => "黑板",
            _ => "白板",
        };

        let current_texture = self.canvas_texture;
        let mut bar = floating_toolbar("zoom-bar", cx);

        // Texture picker: a popover like the AI bar's 低/中/高 — the button
        // toggles it, options pick directly; no cycling through states.
        let texture_picker = {
            // No active tint on the button itself — every texture state reads
            // the same (白板 included).
            let trigger = Button::new("texture-picker")
                .compact()
                .ghost()
                .px_2()
                .child(tex_label)
                .aria_expanded(self.texture_picker_open)
                .tooltip("画布表面");
            Popover::new("texture-picker-popover")
                .trigger(trigger)
                .anchor(Anchor::BottomLeft)
                .offset(px(6.0))
                .open(self.texture_picker_open)
                .on_open_change({
                    let weak = weak_tex.clone();
                    move |open, _, cx| {
                        weak.update(cx, |this, cx| {
                            this.texture_picker_open = *open;
                            cx.notify();
                        })
                        .ok();
                    }
                })
                .content(move |_, _, _cx| {
                    let mut options = v_flex().gap_0p5().p_1().w_12();
                    for (i, (label, texture, bg)) in [
                        // 表面预设：底色 + 纹理成对出现，名字即效果。
                        ("白板", None, None),
                        ("水彩", Some(PaperTexture::Grain), Some(0xf7f2e8)),
                        ("牛皮", Some(PaperTexture::Kraft), Some(0xc9a66b)),
                        ("黑板", Some(PaperTexture::Chalkboard), Some(0x2a5240)),
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        let active = current_texture == texture;
                        let weak_pick = weak_tex.clone();
                        options = options.child(
                            Button::new(("texture-opt", i))
                                .ghost()
                                .child(label)
                                .selected(active)
                                .aria_selected(active)
                                .on_click(move |_, _, cx| {
                                    weak_pick
                                        .update(cx, |this, cx| {
                                            this.texture_picker_open = false;
                                            this.apply_surface(texture, bg, cx);
                                        })
                                        .ok();
                                }),
                        );
                    }
                    options
                })
        };
        bar = bar.content(texture_picker);
        bar = bar.child(bar_text_button("zoom-out", "−").on_click(move |_, _, cx| {
            weak_out.update(cx, |this, cx| this.zoom_by(0.8, cx)).ok();
        }));
        bar = bar.child(
            // Double-click the percentage to reset zoom to 100%, replacing the
            // dedicated reset button (Excalidraw/Figma behavior). GPUI has no
            // on_double_click helper, so the click handler counts the clicks.
            Button::new("zoom-percent")
                .compact()
                .ghost()
                .px_2()
                .child(percent)
                .tooltip("双击恢复 100%")
                .on_click(move |event, _, cx| {
                    if event.click_count() >= 2 {
                        weak_reset.update(cx, |this, cx| this.zoom_reset(cx)).ok();
                    }
                }),
        );
        bar = bar.child(bar_text_button("zoom-in", "+").on_click(move |_, _, cx| {
            weak_in.update(cx, |this, cx| this.zoom_by(1.25, cx)).ok();
        }));
        bar = bar.child(
            bar_icon_button("zoom-fit", false, ic::zoom_fit(icon_color(false, cx)), cx)
                .tooltip("适配内容")
                .on_click(move |_, _, cx| {
                    weak_fit
                        .update(cx, |this, cx| {
                            this.fit_content(cx);
                            cx.notify();
                        })
                        .ok();
                }),
        );
        bar = bar.child(
            bar_icon_button(
                "toggle-grid",
                grid_on,
                ic::grid(icon_color(grid_on, cx)),
                cx,
            )
            .tooltip("网格")
            .on_click(move |_, _, cx| {
                weak_grid
                    .update(cx, |this, cx| {
                        this.show_grid = !this.show_grid;
                        this.mark_dirty();
                        cx.notify();
                    })
                    .ok();
            }),
        );
        // Canvas surface swatches: white board / green chalkboard
        // / black chalkboard. Same colors the AI's
        // set_canvas_background presets use.
        let mut swatches = div().flex().flex_row().gap_1().items_center();
        for (i, (_name, color)) in [
            ("白板", None),
            ("墨绿黑板", Some(0x2A5240_u32)),
            ("黑板黑", Some(0x1F1F1F_u32)),
        ]
        .into_iter()
        .enumerate()
        {
            let weak_bg = weak.clone();
            let active = self.canvas_background == color;
            swatches = swatches.child(
                div()
                    .id(gpui::ElementId::named_usize("bg-swatch", i))
                    .test_support()
                    .w_4()
                    .h_4()
                    .rounded_full()
                    .cursor_pointer()
                    .border_1()
                    .when(active, |d| d.border_2().border_color(theme.primary))
                    .when(!active, |d| d.border_color(theme.border))
                    .bg(match color {
                        Some(c) => color_u32(c, 1.0),
                        None => white(),
                    })
                    .on_click(move |_, _, cx| {
                        weak_bg
                            .update(cx, |this, cx| this.set_canvas_background(color, cx))
                            .ok();
                    }),
            );
        }
        bar = bar.content(swatches);

        div()
            .absolute()
            .bottom_3()
            .when(panel_open, |d| d.right(px(panel_width + INSET)))
            .when(!panel_open, |d| d.right(px(INSET)))
            .child(shielded(bar))
    }

    /// Bottom-left slide page bar: prev/next, page indicator, present, add.
    /// Shown whenever the board is in editing mode (always, so a deck can be
    /// started before any page exists).
    fn render_page_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        use crate::icons as ic;
        let weak = cx.weak_entity();
        let (weak_prev, weak_next, weak_present, weak_del) =
            (weak.clone(), weak.clone(), weak.clone(), weak.clone());
        // Both branches below capture the add-page handler.
        let (weak_add_empty, weak_add) = (weak.clone(), weak.clone());
        let total = self.scene.pages.len();
        let current = self
            .current_page_index()
            .map(|i| i + 1)
            .unwrap_or(if total > 0 { 1 } else { 0 });
        let indicator = format!("{current}/{total}");

        let mut bar = floating_toolbar("page-bar", cx);
        if total == 0 {
            // No pages yet: the bar is just "add page" — flip controls and the
            // page counter only make sense once pages exist.
            bar = bar.child(
                bar_icon_button(
                    "page-add",
                    false,
                    Icon::new(IconName::Plus)
                        .size(px(crate::icons::S))
                        .text_color(icon_color(false, cx)),
                    cx,
                )
                .tooltip("新建页面")
                .on_click(move |_, _, cx| {
                    weak_add_empty
                        .update(cx, |this, cx| this.add_page_manual(cx))
                        .ok();
                }),
            );
        } else {
            bar = bar.child(
                bar_icon_button(
                    "page-prev",
                    false,
                    Icon::new(IconName::ChevronLeft)
                        .size(px(crate::icons::S))
                        .text_color(icon_color(false, cx)),
                    cx,
                )
                .tooltip("上一页")
                .on_click(move |_, _, cx| {
                    weak_prev
                        .update(cx, |this, cx| this.goto_prev_page(cx))
                        .ok();
                }),
            );
            bar = bar.content(
                div()
                    .id("page-indicator")
                    .test_support()
                    .min_w_10()
                    .text_center()
                    .text_sm()
                    .child(indicator),
            );
            bar = bar.child(
                bar_icon_button(
                    "page-next",
                    false,
                    Icon::new(IconName::ChevronRight)
                        .size(px(crate::icons::S))
                        .text_color(icon_color(false, cx)),
                    cx,
                )
                .tooltip("下一页")
                .on_click(move |_, _, cx| {
                    weak_next
                        .update(cx, |this, cx| this.goto_next_page(cx))
                        .ok();
                }),
            );
            bar = bar.child(
                bar_text_button("present-start", "▶")
                    .tooltip("演示")
                    .on_click(move |_, window, cx| {
                        weak_present
                            .update(cx, |this, cx| this.start_presenting(window, cx))
                            .ok();
                    }),
            );
            bar = bar.child(
                bar_icon_button(
                    "page-add",
                    false,
                    Icon::new(IconName::Plus)
                        .size(px(crate::icons::S))
                        .text_color(icon_color(false, cx)),
                    cx,
                )
                .tooltip("新建页面")
                .on_click(move |_, _, cx| {
                    weak_add
                        .update(cx, |this, cx| this.add_page_manual(cx))
                        .ok();
                }),
            );
            bar = bar.child(
                bar_icon_button("page-del", false, ic::trash(icon_color(false, cx)), cx)
                    .tooltip("删除本页")
                    .on_click(move |_, _, cx| {
                        weak_del
                            .update(cx, |this, cx| this.delete_current_page(cx))
                            .ok();
                    }),
            );
        }

        div()
            .absolute()
            .bottom_3()
            .left_3()
            // Keep the page bar clear of the left explorer panel.
            .when(self.explorer_open, |d| d.left(px(Self::EXPLORER_W + 12.0)))
            .child(shielded(bar))
    }

    /// Full-screen presentation overlay: floating page controls in the same
    /// icon family as the editing page bar — prev / counter / next / exit.
    /// Hidden while the pointer idles (see `bump_present_chrome`) so the
    /// slide owns the screen; any movement brings it back.
    fn render_present_overlay(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let weak = cx.weak_entity();
        let (weak_prev, weak_next, weak_exit) = (weak.clone(), weak.clone(), weak.clone());
        let total = self.scene.pages.len();
        let current = self.presenting.map(|i| i + 1).unwrap_or(1);
        let ic_s = px(crate::icons::S);
        div()
            .absolute()
            .bottom_4()
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .when(self.present_chrome_visible, |d| {
                let bar = floating_toolbar("present-bar", cx)
                    .gap_1p5()
                    .child(
                        bar_icon_button(
                            "present-prev",
                            false,
                            Icon::new(IconName::ChevronLeft)
                                .size(ic_s)
                                .text_color(icon_color(false, cx)),
                            cx,
                        )
                        .tooltip("上一页")
                        .on_click(move |_, _, cx| {
                            weak_prev
                                .update(cx, |this, cx| this.goto_prev_page(cx))
                                .ok();
                        }),
                    )
                    .content(
                        div()
                            .min_w_12()
                            .text_center()
                            .text_sm()
                            .child(format!("{current}/{total}")),
                    )
                    .child(
                        bar_icon_button(
                            "present-next",
                            false,
                            Icon::new(IconName::ChevronRight)
                                .size(ic_s)
                                .text_color(icon_color(false, cx)),
                            cx,
                        )
                        .tooltip("下一页")
                        .on_click(move |_, _, cx| {
                            weak_next
                                .update(cx, |this, cx| this.goto_next_page(cx))
                                .ok();
                        }),
                    )
                    // A slim divider, then exit.
                    .content(bar_divider())
                    .child(
                        bar_icon_button(
                            "present-exit",
                            false,
                            Icon::new(IconName::Close)
                                .size(ic_s)
                                .text_color(icon_color(false, cx)),
                            cx,
                        )
                        .tooltip("退出演示")
                        .on_click(move |_, window, cx| {
                            weak_exit
                                .update(cx, |this, cx| this.exit_presenting(window, cx))
                                .ok();
                        }),
                    );
                d.child(shielded(bar))
            })
    }

    /// Pointer moved while presenting: show the page controls and restart
    /// the idle clock that hides them.
    fn bump_present_chrome(&mut self, cx: &mut Context<Self>) {
        if self.presenting.is_none() {
            return;
        }
        self.present_last_move = Some(std::time::Instant::now());
        if !self.present_chrome_visible {
            self.present_chrome_visible = true;
            cx.notify();
        }
    }

    fn render_notice_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = crate::theme::chrome(cx);
        let mut text = String::new();
        if let Some(path) = &self.file_path {
            text.push_str(
                path.file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("untitled"),
            );
            if self.dirty {
                text.push_str(" •");
            }
        } else if self.dirty {
            text.push_str("未保存 •");
        }
        // Transient messages now surface as app toasts (flushed at the top
        // of render); this bar is the persistent file/dirty status only.
        div()
            .absolute()
            // Stack above the page bar (which owns the bottom-left corner).
            .bottom(px(56.0))
            .left_3()
            .when(self.explorer_open, |d| d.left(px(Self::EXPLORER_W + 12.0)))
            .text_xs()
            .text_color(theme.muted_foreground)
            .child(text)
    }
}

/// The update-confirm dialog: snapshot of `update_state` at open time.
/// Ready → 稍后 / 重启应用 (restart installs); Error → 知道了 (dismiss).
/// Other states open nothing. Uses `open_alert_dialog` — a plain 0.9
/// `Dialog` renders no buttons from `button_props`, so the old `open_dialog`
/// version showed the "重启后生效" text with no way to actually restart.
fn open_update_dialog(
    window: &mut Window,
    cx: &mut App,
    state: &crate::updater::UpdateState,
    weak: &WeakEntity<BoardView>,
) {
    let theme = crate::theme::chrome(cx);
    use crate::updater::UpdateState;
    let (title, body, restartable) = match state {
        UpdateState::Ready { version, notes, .. } => {
            let mut body = format!("新版本 v{version} 已下载并通过签名校验，重启后生效。");
            // First line of the release notes, char-safe truncated (the
            // old banner sliced bytes, which panics mid-UTF-8 on Chinese).
            if let Some(line) = notes.lines().next() {
                let line = line.trim();
                if !line.is_empty() {
                    let max = 48usize;
                    let short: String = line.chars().take(max).collect();
                    body.push_str("\n更新内容：");
                    body.push_str(&short);
                    if line.chars().count() > max {
                        body.push('…');
                    }
                }
            }
            (format!("新版本 v{version} 已就绪"), body, true)
        }
        UpdateState::Error { message } => ("更新失败".to_string(), message.clone(), false),
        _ => return,
    };
    let weak_ok = weak.clone();
    let weak_cancel = weak.clone();
    // The open_alert_dialog builder is an Fn (it may run again), so everything
    // it hands inward is cloned per invocation rather than moved.
    window.open_alert_dialog(cx, move |alert, _, _| {
        let body = body.clone();
        let weak_ok = weak_ok.clone();
        let weak_cancel = weak_cancel.clone();
        let alert = alert.title(title.clone()).description(
            div()
                .text_sm()
                .text_color(theme.muted_foreground)
                .py_1()
                .child(body),
        );
        if restartable {
            alert
                .confirm()
                .ok_text("重启应用")
                .cancel_text("稍后")
                .on_ok(move |_, _, cx| {
                    weak_ok
                        .update(cx, |this, cx| this.install_and_restart(cx))
                        .ok();
                    true
                })
                .on_cancel(|_, _, _| true)
        } else {
            alert.ok_text("知道了").on_ok(move |_, _, cx| {
                // Error is transient — acknowledge it back to Idle so
                // the red title-bar icon goes away.
                weak_cancel
                    .update(cx, |this, cx| this.dismiss_update(cx))
                    .ok();
                true
            })
        }
    });
}

#[cfg(test)]
mod image_insert_tests {
    use super::{apply_fill_style, fit_image};
    use crate::scene::{ElementStyle, FillStyle};

    fn approx(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    /// U-BR-003：大图缩进视口 45%、保持比例；小图不放大。
    #[test]
    fn fit_image_downscales_keeps_aspect_never_upscales() {
        // 大图：2000×1000 放进 400×400 → 400×200。
        let (w, h) = fit_image(2000.0, 1000.0, 400.0, 400.0);
        assert!(approx(w, 400.0) && approx(h, 200.0), "got {w}x{h}");
        // 竖图：500×2000 放进 300×600 → 150×600。
        let (w, h) = fit_image(500.0, 2000.0, 300.0, 600.0);
        assert!(approx(w, 150.0) && approx(h, 600.0), "got {w}x{h}");
        // 小图：不放大。
        let (w, h) = fit_image(50.0, 40.0, 400.0, 400.0);
        assert!(approx(w, 50.0) && approx(h, 40.0), "got {w}x{h}");
        // 退化输入不崩、不出 0。
        let (w, h) = fit_image(0.0, 0.0, 400.0, 400.0);
        assert!(w >= 1.0 && h >= 1.0, "got {w}x{h}");
    }

    /// U-BR-002：点「渐」且无底色 → 自动补天蓝底；有底色 → 保留原色；
    /// 其他填充样式不动底色。
    #[test]
    fn gradient_button_defaults_background_only_when_missing() {
        let mut s = ElementStyle::default();
        apply_fill_style(&mut s, FillStyle::Gradient);
        assert_eq!(s.fill_style, FillStyle::Gradient);
        assert_eq!(s.background, Some(0xa5d8ff), "missing bg must default");

        let mut s = ElementStyle::default();
        s.background = Some(0xffe8cc);
        apply_fill_style(&mut s, FillStyle::Gradient);
        assert_eq!(s.background, Some(0xffe8cc), "existing bg must be kept");

        let mut s = ElementStyle::default();
        apply_fill_style(&mut s, FillStyle::Solid);
        assert_eq!(s.background, None, "non-gradient styles must not set bg");
    }
}

#[cfg(test)]
mod time_tests {
    use super::now_line;

    #[test]
    fn now_line_has_expected_shape() {
        let line = now_line();
        assert!(line.starts_with("当前时间："), "{line}");
        assert!(
            line.contains("年") && line.contains("月") && line.contains("日"),
            "{line}"
        );
        assert!(line.contains("星期"), "{line}");
        // %-m / %-d: no leading zeros on month or day.
        assert!(!line.contains("年0"), "{line}");
    }
}

/// Procedural paper-grain tile: 256×256 BGRA speckle, one variant per
/// material. Deterministic (xorshift) so the grain is stable across runs.
fn paper_tile(kind: PaperTexture) -> std::sync::Arc<RenderImage> {
    const N: usize = 256;
    let mut seed: u32 = match kind {
        PaperTexture::Grain => 0x1D3F,
        PaperTexture::Kraft => 0x5E17,
        PaperTexture::Chalkboard => 0x9E37,
    };
    let mut rand = move || -> u32 {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed
    };
    let mut buf = vec![0u8; N * N * 4];
    for i in 0..(N * N) {
        let v = rand();
        let (r, g, b, a): (u8, u8, u8, u8) = match kind {
            // 水彩纸：暖白底上的深色细颗粒（4–17% alpha 冷压纸纹）
            PaperTexture::Grain => {
                let a = ((v >> 8) % 34 + 10) as u8;
                (0x40, 0x3e, 0x3a, a)
            }
            // 牛皮纸：暖棕纤维横向成行，铺在牛皮纸底色上
            PaperTexture::Kraft => {
                let row = i / N;
                let boost: f32 = if row % 3 == 0 { 2.2 } else { 1.3 };
                let a = ((v >> 7) as f32 % 32.0 * boost) as u8;
                (0x5a, 0x40, 0x22, a)
            }
            // 黑板：墨绿底上的白色粉笔粉尘（8–33% alpha，经典黑板质感）
            PaperTexture::Chalkboard => {
                let lum = 0xf2;
                let a = if v % 6 == 0 {
                    ((v >> 8) % 64 + 20) as u8
                } else {
                    0
                };
                (lum, lum, lum, a)
            }
        };
        let o = i * 4;
        buf[o] = b;
        buf[o + 1] = g;
        buf[o + 2] = r;
        buf[o + 3] = a;
    }
    let image =
        image::RgbaImage::from_raw(N as u32, N as u32, buf).expect("paper tile buffer size");
    std::sync::Arc::new(RenderImage::new(vec![image::Frame::new(image)]))
}
