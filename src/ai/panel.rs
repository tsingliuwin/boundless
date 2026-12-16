//! AI side panel: chat with SSE streaming, insert-to-canvas. Model/provider
//! settings live in the app-wide settings page (crate::settings_page).
//!
//! Input fields use gpui-component's `InputState`/`Input` (multi-line with
//! auto-grow, IME, selection, clipboard) instead of a hand-rolled TextField.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use futures::StreamExt;
use gpui::prelude::*;
use gpui::*;
use gpui_base::TestSupportExt;
use gpui_component::alert::Alert;
use gpui_component::bubble::{Bubble, BubbleVariant};
use gpui_component::button::{Button, ButtonVariants, Toggle, ToggleGroup, ToggleVariants};
use gpui_component::collapsible::Collapsible;
use gpui_component::diff::{Diff, DiffFile, DiffHunkSeparator, DiffInlineUnit, DiffState};
use gpui_component::empty::{
    Empty, EmptyDescription, EmptyHeader, EmptyMedia, EmptyMediaVariant, EmptyTitle,
};
use gpui_component::input::{InputEvent, Textarea, TextareaState};
use gpui_component::message::{Message, MessageAlignment, MessageContent};
use gpui_component::message_scroller::{MessageScroller, MessageScrollerState};
use gpui_component::notification::Notification;
use gpui_component::popover::Popover;
use gpui_component::shimmer::ShimmerText;
use gpui_component::skeleton::Skeleton;
use gpui_component::text::{TextView, TextViewState};
use gpui_component::{h_flex, v_flex, ActiveTheme as _, Icon, IconName, Sizable, WindowExt};

use crate::board::BoardView;

use super::agent::{AgentEvent, AgentRequest, BoundlessAgent};
use super::canvas_ops::{
    text_edit_hunks, text_edit_of, text_edit_patch, text_insert_patch, CanvasOpReply, TextEdit,
};
use super::client::ChatMessage;
use super::settings::{AiSettings, ReasoningLevel};
use super::store::{self, create_session, list_sessions, load_messages};
use super::tools::ElementSnapshot;

// ---------------------------------------------------------------------
// AiPanel
// ---------------------------------------------------------------------

struct StreamingState {
    buffer: String,
    cancel: Arc<AtomicBool>,
    /// Ordered reasoning/tool steps as the agent works, in execution order.
    /// Reasoning deltas append to the last step iff it's already a Reasoning
    /// step; a tool call always starts a fresh step. This keeps the
    /// "think → tool → think → tool" loop visible.
    steps: Vec<super::client::AssistantStep>,
    /// True from the first reasoning delta until the model moves on to text
    /// output, a tool call, or Done. The live reasoning step stays expanded
    /// while this is true — it must NOT flip off on mere streaming pauses
    /// (network chunking), or the panel flickers collapse/expand.
    reasoning_active: bool,
    _task: Task<()>,
}

pub struct AiPanel {
    board: WeakEntity<BoardView>,
    settings: AiSettings,
    /// Display mode: false = the classic right-docked chat panel; true = the
    /// compact bottom bar (one-line streaming status above the input), the
    /// ChatGPT-canvas style where the agent's actions are watched on the
    /// board itself. Mirrored to `BoardView::chat_compact` so the mode
    /// survives close/reopen.
    compact: bool,
    /// Workspace-relative path of the board the conversations belong to.
    /// None = untitled board (sessions stay unbound). Conversation resume
    /// picks the board's newest session.
    active_board: Option<String>,
    /// The currently active session's id.
    session_id: String,
    messages: Vec<ChatMessage>,
    streaming: Option<StreamingState>,
    error: Option<String>,
    /// Multi-line chat input (auto-grow 3..8 lines) — the docked panel's.
    input: Entity<TextareaState>,
    /// The compact bar's input: auto-grow 1..4 lines. At rest the bar is a
    /// one-line pill; typing more lines grows it (up to 4), and beyond that
    /// the input scrolls in place. (Pin-the-height + rely on internal scroll
    /// does NOT work: gpui-component's multi-line `Input` root is `h_auto`,
    /// so inside a one-line clipping box the element still lays out at full
    /// content height, concludes everything is visible, and never scrolls —
    /// only the first line shows.) Separate from `input` because its
    /// min-rows differ; drafts are carried across on mode switches.
    compact_input: Entity<TextareaState>,
    /// Transient panel-level notice (e.g. session save/load failures). Shown
    /// as a slim dismissible bar under the header.
    notice: Option<String>,
    /// Current reasoning-effort selection, mirrored to settings on send.
    reasoning: ReasoningLevel,
    /// Whether the compact bar's reasoning-level picker popup is open.
    reasoning_popup_open: bool,
    /// When true, the chat input is cleared at the next render (InputState's
    /// set_value needs a Window, which is only available in render / event
    /// handlers that receive one).
    pending_clear_input: bool,
    /// 本条用户消息是否已做过「只说不画」的自动重试（每条消息最多一次）。
    narration_retried: bool,
    /// Indices of steps the user has manually expanded/collapsed in the live
    /// streaming bubble. A step present here is force-toggled from its default
    /// (reasoning steps default open while streaming, closed after; tool steps
    /// default closed). Absent = use the default.
    open_stream_steps: std::collections::HashSet<usize>,
    /// Keys of (message index, step index) the user has toggled open in a
    /// completed message. All steps default to collapsed once streaming ends.
    open_done_steps: std::collections::HashSet<(usize, usize)>,
    /// Parsed reply text, owned by the panel rather than by the text view:
    /// it can then tell when a long reply is still being parsed in the
    /// background (a skeleton stands in until it lands), and hear where the
    /// reader's selection settles. Keyed by the id of the text block.
    reply_states: RefCell<HashMap<ElementId, Entity<TextViewState>>>,
    /// The before/after view of each text-editing tool step, built the first
    /// time the step is shown expanded and kept. Keyed like `open_done_steps`.
    diff_states: RefCell<HashMap<(usize, usize), Entity<DiffState>>>,
    /// The reply text the reader selected and the message it is in. That
    /// message offers 「引用追问」 until the selection clears or is used.
    quote: Option<(usize, String)>,
    /// Scrolling state of the messages area, gpui-component's transcript list.
    /// It owns only the list's bookkeeping — which rows exist and how tall each
    /// was last measured — and follows the tail for as long as the reader
    /// stays at the bottom. Kept in step with the messages by
    /// [`Self::rows_appended`] and friends.
    scroller: Entity<MessageScrollerState>,
    /// Scroll handle for the live (actively streaming) reasoning body. Pinned
    /// to the body's bottom on every reasoning flush, and shared with the
    /// body's wheel handler for nested-scroll containment.
    live_reasoning_scroll: ScrollHandle,
    /// Current panel width in px. User-resizable via the left edge handle.
    width: f32,
    /// The currently active scenario skill, written by the `use_skill` tool
    /// when the model loads a spec. Its body is prepended to the next turn's
    /// runtime context so the spec stays in scope (chat history carries no
    /// tool results). Cleared on new session.
    active_skill: super::skills::ActiveSkill,
    _subscriptions: Vec<Subscription>,
}

/// The reasoning-effort levels, lowest first.
const REASONING_LEVELS: [ReasoningLevel; 3] = [
    ReasoningLevel::Low,
    ReasoningLevel::Medium,
    ReasoningLevel::High,
];

/// Default / min / max panel width in px.
pub const DEFAULT_WIDTH: f32 = 360.0;
/// Design width of the compact bottom bar (the floating conversation input)
/// on a roomy window.
pub const COMPACT_BAR_WIDTH: f32 = 680.0;
/// Horizontal room the bottom floats need, measured from the bar's center:
/// the zoom bar (bottom-right, ≈ 336px incl. inset since it went over to the
/// kit's buttons) is the wider of the two floats, and a centered bar must
/// clear it on both sides plus a gap.
const FLOATS_RESERVE: f32 = 690.0;

/// Adaptive compact-bar width: full 680px on roomy canvases, shrinking on
/// narrow ones so the centered bar clears the page/zoom floats instead of
/// overlapping them. `span` is the width of the area the bar centers in
/// (window minus the open explorer).
pub fn compact_bar_width(span: f32) -> f32 {
    (span - FLOATS_RESERVE).clamp(320.0, COMPACT_BAR_WIDTH)
}
const MIN_WIDTH: f32 = 280.0;
const MAX_WIDTH: f32 = 640.0;

/// Maximum height of a step body (streaming reasoning, or an expanded
/// reasoning/tool detail). Longer content scrolls inside the body instead of
/// filling the whole messages area.
const STEP_BODY_MAX_H: f32 = 320.0;

/// Estimated height of a transcript row the list has not laid out yet — a
/// short reply with its steps. Measured heights replace the estimate as rows
/// render; it only sizes the scrollbar of a conversation that was just
/// opened, whose rows above the viewport have never been built.
const ROW_HEIGHT_ESTIMATE: f32 = 120.0;

/// Room around the transcript and between its rows. The list carries its
/// padding on its rows (gpui-component moves it there so the scroll extent
/// covers it), see `render`.
const TRANSCRIPT_INSET: f32 = 16.0;
const TRANSCRIPT_GAP: f32 = 12.0;

/// Marker value carried by the resize drag. The width is computed statelessly
/// from the live pointer position in `on_drag_move` (panel is right-docked), so
/// this needs no fields — it exists only so GPUI's drag API has a value/preview
/// type to track. Implements `Render` because the drag API requires a preview
/// view; its render is an invisible zero-size element.
#[derive(Clone, Copy, Default)]
struct ResizeDrag;

impl Render for ResizeDrag {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        // Invisible drag preview: resizing shouldn't show a floating chip.
        div().size_0()
    }
}

impl AiPanel {
    pub fn new(
        board: WeakEntity<BoardView>,
        active_board: Option<String>,
        compact: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let settings = AiSettings::load();

        // Chat input: multi-line, auto-grow 3..8 lines. 0.7 moved multi-line
        // editing onto TextareaState (InputState is single-line only).
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("给 AI 发送消息…")
                .auto_grow(3, 8)
        });
        // Compact bar's input: auto-grow from one line (keeps the pill slim
        // at rest) up to 4 lines; longer content scrolls inside.
        let compact_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("给 AI 发送消息…")
                .auto_grow(1, 4)
        });

        let mut subscriptions = Vec::new();
        // Enter (without Shift) in the chat input sends the message.
        for input in [&input, &compact_input] {
            subscriptions.push(
                cx.subscribe(input, |this, _entity, event: &InputEvent, cx| {
                    if let InputEvent::PressEnter { secondary, .. } = event {
                        if !secondary {
                            this.send_message(cx);
                        }
                    }
                }),
            );
        }

        // Load stored sessions for this board; resume the most recent one if
        // any, else start a fresh (not-yet-persisted) session.
        let sessions = list_sessions()
            .into_iter()
            .filter(|s| s.board == active_board)
            .collect::<Vec<_>>();
        let (session_id, messages) = match sessions.first() {
            Some(latest) => {
                let id = latest.id.clone();
                let msgs = load_messages(&id).unwrap_or_default();
                (id, msgs)
            }
            None => (create_session(), Vec::new()),
        };
        // A resumed conversation opens at its latest reply: the list follows
        // its tail from the start.
        let scroller = cx.new(|cx| {
            MessageScrollerState::new(messages.len(), cx)
                .with_uniform_item_height(px(ROW_HEIGHT_ESTIMATE))
        });

        Self {
            board,
            reasoning: settings.reasoning_effort,
            reasoning_popup_open: false,
            settings,
            compact,
            active_board,
            input,
            compact_input,
            session_id,
            messages,
            streaming: None,
            error: None,
            notice: None,
            pending_clear_input: false,
            narration_retried: false,
            open_stream_steps: HashSet::new(),
            open_done_steps: HashSet::new(),
            reply_states: RefCell::new(HashMap::new()),
            diff_states: RefCell::new(HashMap::new()),
            quote: None,
            scroller,
            live_reasoning_scroll: ScrollHandle::new(),
            width: DEFAULT_WIDTH,
            active_skill: super::skills::ActiveSkill::new(),
            _subscriptions: subscriptions,
        }
    }

    /// Current panel width in px (for the board to offset its chrome).
    pub fn width(&self) -> f32 {
        self.width
    }

    /// Re-read settings from disk after the user saved the settings page, so
    /// the model label and the next request pick up the new values. The
    /// reasoning-effort toggle is re-synced too (the page never writes it, so
    /// this is a no-op in practice).
    pub fn reload_settings(&mut self, cx: &mut Context<Self>) {
        self.settings = AiSettings::load();
        self.reasoning = self.settings.reasoning_effort;
        cx.notify();
    }

    /// Set the reasoning-effort level, persist it to settings, and refresh.
    fn set_reasoning(&mut self, level: ReasoningLevel, cx: &mut Context<Self>) {
        self.reasoning = level;
        self.settings.reasoning_effort = level;
        if let Err(e) = self.settings.save() {
            eprintln!("failed to persist reasoning effort: {e}");
        }
        cx.notify();
    }

    fn send_message(&mut self, cx: &mut Context<Self>) {
        if self.streaming.is_some() {
            return;
        }
        // Read the prompt from whichever input the visible mode uses.
        let text = self.active_input().read(cx).value().to_string();
        let text = text.trim().to_string();
        if text.is_empty() {
            return;
        }
        // Keep settings' reasoning level in sync with the toolbar selection.
        self.settings.reasoning_effort = self.reasoning;
        // Defer clearing the input: InputState::set_value needs a Window,
        // which subscribe callbacks don't have. The flag is consumed in render.
        self.pending_clear_input = true;
        self.narration_retried = false;
        self.error = None;
        let msg = ChatMessage::user(text);
        self.persist(&msg, cx);
        self.messages.push(msg);
        self.rows_appended(1, cx);
        self.start_agent(cx);
        // The reader just wrote to the assistant: bring them to their message
        // and its reply, wherever in the transcript they were reading.
        self.scroll_to_latest(cx);
    }

    /// Append a message to the current session's JSONL file. Failures are
    /// surfaced as a notice rather than aborting the conversation - an
    /// in-memory-only session is still usable.
    fn persist(&mut self, msg: &ChatMessage, cx: &mut Context<Self>) {
        if let Err(e) = store::append_message(&self.session_id, msg, self.active_board.as_deref()) {
            self.notice = Some(format!("会话保存失败: {e}"));
        }
        // Keep the explorer's session level in sync (new session appears,
        // preview/count update).
        self.board
            .update(cx, |board, cx| board.refresh_explorer_sessions(cx))
            .ok();
    }

    /// True while an agent run is in flight. Board switches are refused during
    /// this window so the in-progress reply can't land in the wrong session.
    pub fn is_streaming(&self) -> bool {
        self.streaming.is_some()
    }

    /// Display mode: true = compact bottom bar, false = docked panel.
    pub fn is_compact(&self) -> bool {
        self.compact
    }

    /// The input entity for the currently visible mode.
    fn active_input(&self) -> &Entity<TextareaState> {
        if self.compact {
            &self.compact_input
        } else {
            &self.input
        }
    }

    /// Switch display mode and mirror the preference to the board so it
    /// survives close/reopen (the board also re-layouts its chrome offsets).
    pub fn set_compact(&mut self, compact: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.compact == compact {
            return;
        }
        self.compact = compact;
        // Carry the draft across: the two modes use separate InputStates.
        let (from, to) = if compact {
            (&self.input, &self.compact_input)
        } else {
            (&self.compact_input, &self.input)
        };
        let draft = from.read(cx).value().to_string();
        to.update(cx, |s, cx| s.set_value(draft.clone(), window, cx));
        // Pass the width along: the board's handler runs while this panel is
        // mutably borrowed, so reading the panel there again would panic.
        let width = self.width;
        self.board
            .update(cx, |board, cx| board.set_chat_compact(compact, width, cx))
            .ok();
        cx.notify();
    }

    /// The session the panel currently shows (explorer highlight).
    pub fn active_session_id(&self) -> &str {
        &self.session_id
    }

    /// Switch to a specific stored session of the active board — the
    /// explorer's session level uses this to open a past conversation.
    pub fn activate_session(&mut self, id: String, cx: &mut Context<Self>) {
        self.switch_session(id, cx);
    }

    /// Start a fresh conversation bound to the active board (the explorer's
    /// "new session" button). Binding is written with the first message.
    pub fn start_new_session(&mut self, cx: &mut Context<Self>) {
        self.new_session(cx);
    }

    /// Bind the panel to a board: filter the session list, and resume that
    /// board's newest conversation (or start a fresh one). Called on board
    /// open/create/workspace switches; refused while streaming (the caller
    /// surfaces a notice).
    pub fn set_active_board(&mut self, board: Option<String>, cx: &mut Context<Self>) {
        if self.active_board == board {
            return;
        }
        self.active_board = board;
        let sessions = list_sessions()
            .into_iter()
            .filter(|s| s.board == self.active_board)
            .collect::<Vec<_>>();
        match sessions.first() {
            Some(latest) => {
                self.session_id = latest.id.clone();
                self.messages = load_messages(&latest.id).unwrap_or_default();
            }
            None => {
                self.session_id = create_session();
                self.messages = Vec::new();
            }
        }
        // Caller refuses to switch while streaming; this is belt-and-braces so
        // a leaked stream can't write into the new board's session.
        if let Some(s) = &self.streaming {
            s.cancel.store(true, Ordering::Relaxed);
        }
        self.streaming = None;
        self.error = None;
        self.open_stream_steps.clear();
        self.forget_messages();
        self.active_skill.clear();
        self.rows_replaced(cx);
        cx.notify();
    }

    /// Forget everything keyed by a message's position in the transcript:
    /// it was swapped for another conversation's, and the same positions now
    /// name other messages.
    fn forget_messages(&mut self) {
        self.open_done_steps.clear();
        self.quote = None;
        self.reply_states.borrow_mut().clear();
        self.diff_states.borrow_mut().clear();
    }

    /// Start a brand-new, empty session and switch to it.
    fn new_session(&mut self, cx: &mut Context<Self>) {
        self.stop_streaming(cx);
        self.streaming = None;
        self.error = None;
        self.session_id = create_session();
        self.messages.clear();
        self.forget_messages();
        self.rows_replaced(cx);
        self.active_skill.clear();
        cx.notify();
    }

    // --- Transcript list bookkeeping -------------------------------------
    //
    // The transcript is a virtual list: `scroller` must be told whenever the
    // rows change, or it renders rows against messages that no longer match
    // them. A row is a stored message, plus one more for the reply streaming
    // in (`Self::row_count`).

    /// Number of rows the transcript currently holds.
    fn row_count(&self) -> usize {
        self.messages.len() + usize::from(self.streaming.is_some())
    }

    /// `count` rows were added at the end of the transcript.
    fn rows_appended(&mut self, count: usize, cx: &mut Context<Self>) {
        self.scroller
            .update(cx, |scroller, cx| scroller.append(count, cx));
    }

    /// The reply that was streaming in ended without becoming a message (an
    /// error, or no text at all): its row leaves the transcript.
    fn streaming_row_removed(&mut self, cx: &mut Context<Self>) {
        let last = self.messages.len();
        self.scroller
            .update(cx, |scroller, cx| scroller.splice(last..last + 1, 0, cx));
    }

    /// The whole transcript was swapped for another conversation: forget the
    /// rows measured so far and show the latest reply.
    fn rows_replaced(&mut self, cx: &mut Context<Self>) {
        let count = self.row_count();
        self.scroller
            .update(cx, |scroller, cx| scroller.reset(count, cx));
    }

    /// Resume following the transcript and show its latest row.
    fn scroll_to_latest(&mut self, cx: &mut Context<Self>) {
        self.scroller
            .update(cx, |scroller, cx| scroller.scroll_to_end(cx));
    }

    /// Keep the transcript in step with a reply streaming into its last row.
    /// The list follows its tail by itself and re-measures the rows on screen
    /// at every layout, so a reader at the bottom needs nothing here. A reader
    /// who scrolled up keeps their place, but the streaming row is then out of
    /// view and keeps the height it was last measured at: mark it for
    /// remeasure so the scrollbar still spans the whole transcript.
    fn follow_stream(&mut self, cx: &mut Context<Self>) {
        let last = self.messages.len();
        self.scroller.update(cx, |scroller, cx| {
            if !scroller.is_following_tail() {
                scroller.remeasure_items(last..last + 1, cx);
            }
        });
    }

    /// The reply that was streaming in became a stored message: same row, new
    /// content, so it may now be a different height.
    fn streaming_row_replaced(&mut self, cx: &mut Context<Self>) {
        let last = self.messages.len() - 1;
        self.scroller.update(cx, |scroller, cx| {
            scroller.remeasure_items(last..last + 1, cx)
        });
    }

    /// Switch to an existing session, loading its messages. The explorer's
    /// session level reaches this through [`Self::activate_session`].
    fn switch_session(&mut self, id: String, cx: &mut Context<Self>) {
        if id == self.session_id {
            cx.notify();
            return;
        }
        self.stop_streaming(cx);
        self.streaming = None;
        self.error = None;
        self.active_skill.clear();
        match load_messages(&id) {
            Ok(msgs) => {
                self.session_id = id;
                self.messages = msgs;
                self.forget_messages();
                self.rows_replaced(cx);
            }
            Err(e) => {
                self.notice = Some(format!("加载会话失败: {e}"));
            }
        }
        cx.notify();
    }

    /// Kick off the drawing agent with the current prompt + recent history.
    /// The agent creates a per-request canvas-op channel (its tools' sender);
    /// we drain both the agent event stream and the canvas-op receiver in the
    /// spawned task, applying ops to the board on the main thread.
    fn start_agent(&mut self, cx: &mut Context<Self>) {
        let prompt = match self.messages.last() {
            Some(ChatMessage { role, content, .. }) if role == "user" => content.clone(),
            _ => return,
        };
        // Recent history excluding the just-added prompt (the agent takes the
        // new prompt separately). Keep it bounded.
        let history: Vec<ChatMessage> = self
            .messages
            .iter()
            .rev()
            .skip(1)
            .take(20)
            .cloned()
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();

        // Build the per-turn canvas state in one board access: the element list
        // feeds the `list_elements` tool, and the runtime-context string is
        // prepended to the prompt so the agent sees current state upfront.
        let (snapshot, runtime_context, templates_dir) = self
            .board
            .update(cx, |board, _cx| {
                let snapshot = board.element_snapshot();
                let context = board.runtime_context();
                (snapshot, context, board.templates_dir())
            })
            .unwrap_or_default();
        // Share the snapshot so tools see live state: the main thread refreshes
        // it after every applied op (list_elements + update/delete id checks).
        let snapshot: Arc<Mutex<Vec<ElementSnapshot>>> = Arc::new(Mutex::new(snapshot));
        // Structured run log: every tool call/result/end of this request
        // lands in ~/.boundless/agent-logs/run-<ts>.jsonl for later analysis.
        super::log::begin_run(&prompt, &self.settings.model);

        // Prepend the active skill's spec to the runtime context: a skill
        // loaded via use_skill in an earlier turn is not in the chat history
        // (tool results aren't stored), so the spec rides along with the
        // fresh snapshot each turn.
        let mut runtime_context = runtime_context;
        if let Some(name) = self.active_skill.get() {
            match super::skills::find(&name) {
                Some(skill) => {
                    runtime_context = format!(
                        "当前活动技能规范（{}）：\n\n{}\n\n{runtime_context}",
                        skill.name, skill.body
                    );
                }
                None => self.active_skill.clear(),
            }
        }

        match BoundlessAgent::stream(
            &self.settings,
            prompt,
            history,
            snapshot.clone(),
            runtime_context,
            self.active_skill.clone(),
            templates_dir,
        ) {
            Ok(request) => self.start_stream_task(request, snapshot, cx),
            Err(e) => {
                // Surface in the UI *and* in the run log — a run that dies
                // here otherwise leaves a run-*.jsonl with only `run_start`,
                // which reads as a mystery failure during replay analysis.
                super::log::log_error(&format!("{e:#}"));
                self.error = Some(format!("{e:#}"));
                cx.notify();
            }
        }
        cx.notify();
    }

    fn start_stream_task(
        &mut self,
        request: AgentRequest,
        snapshot: Arc<Mutex<Vec<ElementSnapshot>>>,
        cx: &mut Context<Self>,
    ) {
        // Reset the user's step toggles so each new stream starts from the
        // defaults (reasoning open while streaming, tools collapsed).
        self.open_stream_steps.clear();
        // Fresh scroll handle for the new stream's live reasoning body.
        self.live_reasoning_scroll = ScrollHandle::new();
        let mut events = request.events;
        let cancel = request.cancel;
        let board = self.board.clone();
        let task = cx.spawn(async move |this, cx| {
            // High-frequency deltas (text/reasoning) arrive one-per-token.
            // Instead of calling `this.update()` on every token (which contends
            // for the main-thread lock and can block behind an in-progress
            // render), we buffer them and flush to the panel state on a ~50ms
            // timer — one `this.update()` + `cx.notify()` per flush, not per
            // token. Low-frequency events (tool calls, canvas ops, done, error)
            // are handled immediately. GPUI coalesces same-frame `cx.notify()`
            // calls, and TextView's keyed-state cache debounces the markdown
            // parse to 200ms on a background thread, so the flush rate only
            // controls how often we re-shape the growing text.
            let mut pending_reasoning = String::new();
            let mut pending_delta = String::new();
            let flush_duration = std::time::Duration::from_millis(50);
            loop {
                // Race the next agent event against the flush timer — but only
                // arm the timer when deltas are actually pending. (An always-on
                // timer that acts on empty ticks makes the reasoning panel
                // collapse on every brief network pause and re-expand on the
                // next token — visible as constant flickering.)
                let next = if pending_delta.is_empty() && pending_reasoning.is_empty() {
                    futures::future::Either::Left(events.next().await)
                } else {
                    let timer = cx.background_executor().timer(flush_duration);
                    futures::future::Either::Right(
                        futures::future::select(events.next(), timer).await,
                    )
                };
                // Normalize into an optional event (None = timer fired).
                let event = match next {
                    futures::future::Either::Left(Some(e)) => Some(e),
                    futures::future::Either::Left(None) => break, // stream ended
                    futures::future::Either::Right(futures::future::Either::Left((Some(e), _))) => {
                        Some(e)
                    }
                    // The agent always emits Done/Error before the stream ends
                    // (and pending deltas were flushed before it), so a None
                    // here carries no data loss.
                    futures::future::Either::Right(futures::future::Either::Left((None, _))) => {
                        break
                    }
                    futures::future::Either::Right(futures::future::Either::Right(_)) => None,
                };
                match event {
                    Some(AgentEvent::Delta(text)) => {
                        pending_delta.push_str(&text);
                    }
                    Some(AgentEvent::Reasoning(text)) => {
                        pending_reasoning.push_str(&text);
                    }
                    Some(ev) => {
                        // Flush any pending deltas before handling a discrete
                        // event so the ordering is preserved (text → tool etc.).
                        let pd = std::mem::take(&mut pending_delta);
                        let pr = std::mem::take(&mut pending_reasoning);
                        let keep_going = this
                            .update(cx, |panel, cx| {
                                if !pr.is_empty() {
                                    Self::apply_reasoning(panel, &pr);
                                }
                                if !pd.is_empty() {
                                    Self::apply_delta(panel, &pd);
                                }
                                let go = Self::handle_event(panel, ev, &board, &snapshot, cx);
                                panel.follow_stream(cx);
                                go
                            })
                            .unwrap_or(false);
                        if !keep_going {
                            break;
                        }
                    }
                    None => {
                        // Timer fired — flush pending deltas in one update.
                        // Note: `reasoning_active` is deliberately NOT touched
                        // here. Reasoning streams pause naturally between
                        // network chunks; collapsing the panel on a pause and
                        // re-expanding on the next token is what caused the
                        // visible flickering. It flips only on real event
                        // boundaries (text delta / tool call / Done).
                        let pd = std::mem::take(&mut pending_delta);
                        let pr = std::mem::take(&mut pending_reasoning);
                        if !pd.is_empty() || !pr.is_empty() {
                            this.update(cx, |panel, cx| {
                                if !pr.is_empty() {
                                    Self::apply_reasoning(panel, &pr);
                                }
                                if !pd.is_empty() {
                                    Self::apply_delta(panel, &pd);
                                }
                                // Keep the transcript in step with both
                                // reasoning and text output. (The live
                                // reasoning body additionally scrolls itself
                                // via its own handle — see apply_reasoning.)
                                panel.follow_stream(cx);
                                cx.notify();
                            })
                            .ok();
                        }
                    }
                }
            }
        });
        self.streaming = Some(StreamingState {
            buffer: String::new(),
            cancel,
            steps: Vec::new(),
            reasoning_active: false,
            _task: task,
        });
        self.rows_appended(1, cx);
    }

    /// Append buffered text deltas to the panel's streaming state.
    fn apply_delta(panel: &mut AiPanel, text: &str) {
        if let Some(s) = panel.streaming.as_mut() {
            s.reasoning_active = false;
            s.buffer.push_str(text);
            match s.steps.last() {
                Some(super::client::AssistantStep::Text { .. }) => {
                    if let Some(super::client::AssistantStep::Text { text: t }) = s.steps.last_mut()
                    {
                        t.push_str(text);
                    }
                }
                _ => s.steps.push(super::client::AssistantStep::Text {
                    text: text.to_string(),
                }),
            }
        }
    }

    /// Append buffered reasoning deltas to the panel's streaming state.
    fn apply_reasoning(panel: &mut AiPanel, text: &str) {
        if let Some(s) = panel.streaming.as_mut() {
            s.reasoning_active = true;
            match s.steps.last() {
                Some(super::client::AssistantStep::Reasoning { .. }) => {
                    if let Some(super::client::AssistantStep::Reasoning { text: t }) =
                        s.steps.last_mut()
                    {
                        t.push_str(text);
                    }
                }
                _ => s.steps.push(super::client::AssistantStep::Reasoning {
                    text: text.to_string(),
                }),
            }
        }
        // Keep the live reasoning body pinned to its bottom as it grows. The
        // flag is applied during the next prepaint against the freshly
        // measured content size, so this is exact (no one-frame lag).
        panel.live_reasoning_scroll.scroll_to_bottom();
    }

    /// Handle a discrete (non-delta) event: tool call, canvas op, done, error.
    /// Returns false if the stream should stop.
    fn handle_event(
        panel: &mut AiPanel,
        event: AgentEvent,
        board: &WeakEntity<BoardView>,
        snapshot: &Arc<Mutex<Vec<ElementSnapshot>>>,
        cx: &mut Context<AiPanel>,
    ) -> bool {
        match event {
            AgentEvent::Delta(_) | AgentEvent::Reasoning(_) => true,
            AgentEvent::CanvasOp {
                op,
                pre_assigned_id,
                reply,
            } => {
                // Apply on the main thread, refresh the shared snapshot, and
                // relay the authoritative outcome back to the waiting tool —
                // with the before/after of any text the op wrote, read off
                // the board before the op touches it.
                let reply_value = board
                    .update(cx, |board, cx| {
                        let text_edit = text_edit_of(&op, |id| text_on_board(board, id));
                        let outcome = board.apply_canvas_op(op, pre_assigned_id, cx);
                        let fresh = board.element_snapshot();
                        let mut snap = snapshot.lock().unwrap_or_else(|e| e.into_inner());
                        *snap = fresh;
                        CanvasOpReply { outcome, text_edit }
                    })
                    .unwrap_or_else(|_| {
                        CanvasOpReply::new(Err(crate::ai::canvas_ops::CanvasOpError::internal(
                            "画布操作失败：视图已销毁",
                        )))
                    });
                let _ = reply.send(reply_value);
                cx.notify();
                true
            }
            AgentEvent::ExtractElements {
                ids,
                delete_source,
                reply,
            } => {
                // 模板工具要元素本体：主线程解析前缀、深拷贝（含绑定标签），
                // delete_source 时顺带删除原图；之后同样刷新共享快照。
                let outcome = board
                    .update(cx, |board, cx| {
                        let result = if delete_source {
                            board.extract_and_delete_elements(&ids, cx)
                        } else {
                            board.extract_elements(&ids)
                        };
                        let fresh = board.element_snapshot();
                        let mut snap = snapshot.lock().unwrap_or_else(|e| e.into_inner());
                        *snap = fresh;
                        result
                    })
                    .unwrap_or_else(|_| {
                        Err(crate::ai::canvas_ops::CanvasOpError::internal(
                            "元素提取失败：视图已销毁",
                        ))
                    });
                let _ = reply.send(outcome);
                cx.notify();
                true
            }
            AgentEvent::InsertElements { elements, reply } => {
                // 模板盖章 / 气泡组合：整批插入，一次历史记录。
                let outcome = board
                    .update(cx, |board, cx| {
                        let outcome = board.insert_elements(elements, cx);
                        let fresh = board.element_snapshot();
                        let mut snap = snapshot.lock().unwrap_or_else(|e| e.into_inner());
                        *snap = fresh;
                        outcome
                    })
                    .unwrap_or_else(|_| {
                        Err(crate::ai::canvas_ops::CanvasOpError::internal(
                            "画布插入失败：视图已销毁",
                        ))
                    });
                let _ = reply.send(outcome);
                cx.notify();
                true
            }
            AgentEvent::ToolCall { id, name, args } => {
                super::log::log_tool_call(&name, &args);
                if let Some(s) = panel.streaming.as_mut() {
                    s.reasoning_active = false;
                    s.steps.push(super::client::AssistantStep::Tool {
                        name,
                        args,
                        done: false,
                        error: false,
                        id,
                        result: String::new(),
                        text_edit: None,
                    });
                }
                cx.notify();
                true
            }
            AgentEvent::ToolResult {
                id,
                result,
                is_error,
                text_edit,
            } => {
                super::log::log_tool_result(is_error, &result);
                if let Some(s) = panel.streaming.as_mut() {
                    for step in s.steps.iter_mut() {
                        if let super::client::AssistantStep::Tool {
                            id: step_id,
                            done,
                            error,
                            result: step_result,
                            text_edit: step_edit,
                            ..
                        } = step
                        {
                            if *step_id == id && !*done {
                                *done = true;
                                *error = is_error;
                                *step_result = result.clone();
                                *step_edit = text_edit;
                                break;
                            }
                        }
                    }
                }
                cx.notify();
                true
            }
            AgentEvent::Done {
                text,
                drew_anything,
            } => {
                super::log::end_run(drew_anything, &text);
                // 兜底：模型只输出文字没调用任何绘图工具（flash 级模型的
                // 偶发行为）→ 带着原考题自动重试一次，防止用户白等。
                if !drew_anything && !panel.narration_retried {
                    panel.narration_retried = true;
                    panel.streaming = None;
                    // The retried run gets a streaming row of its own in
                    // place of this one.
                    panel.streaming_row_removed(cx);
                    cx.notify();
                    panel.start_agent(cx);
                    return false;
                }
                panel.finish_streaming(text, drew_anything, cx);
                false
            }
            AgentEvent::Error(err) => {
                super::log::log_error(&err);
                panel.error = Some(err);
                panel.streaming = None;
                panel.streaming_row_removed(cx);
                cx.notify();
                false
            }
        }
    }

    fn finish_streaming(
        &mut self,
        final_text: String,
        drew_anything: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(s) = self.streaming.take() {
            // Prefer the aggregated final text; fall back to the streamed buffer
            // (some providers only emit deltas, never a final response).
            let text = if final_text.trim().is_empty() {
                s.buffer
            } else {
                final_text
            };
            if !text.trim().is_empty() {
                let mut msg = ChatMessage::assistant(text);
                // Preserve the ordered reasoning/tool steps so they survive
                // after streaming - the user can re-expand any step.
                msg.steps = s.steps;
                self.persist(&msg, cx);
                self.messages.push(msg);
                self.streaming_row_replaced(cx);
            } else {
                // Nothing to keep from the reply: its row leaves too.
                self.streaming_row_removed(cx);
            }
            // The model narrated but never called a drawing tool - surface it
            // instead of silently ending, so the user knows nothing was drawn
            // (common with reasoning models that truncate before the tool call,
            // or when the model just plans verbally).
            if !drew_anything {
                self.error = Some("模型未调用任何绘图工具，没有内容被画到画布上。可以再试一次或把需求说得更具体。".to_string());
            }
            // Steps of the finished turn are now persisted; drop live toggles.
            self.open_done_steps.clear();
            cx.notify();
        }
    }

    fn stop_streaming(&mut self, cx: &mut Context<Self>) {
        if let Some(s) = &self.streaming {
            s.cancel.store(true, Ordering::Relaxed);
        }
        // The stream loop will emit Done, which finalizes the partial reply.
        cx.notify();
    }

    fn clear_chat(&mut self, cx: &mut Context<Self>) {
        // "清空" starts a fresh conversation; the previous session's history
        // is preserved on disk and remains selectable from the session list.
        self.new_session(cx);
    }
}

/// The text of the element a tool's `id` names (an 8-char prefix or a full
/// UUID), read off the board.
fn text_on_board(board: &BoardView, id: &str) -> Option<String> {
    board
        .element_snapshot()
        .into_iter()
        .find(|e| e.id.starts_with(id) || id.starts_with(&e.id))
        .and_then(|e| e.text)
}

impl Render for AiPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = crate::theme::chrome(cx);
        // Consume the deferred input-clear flag. send_message (called from a
        // subscribe callback that has no Window) sets it; here we have a Window
        // so InputState::set_value can run. Clear the flag first to avoid
        // re-entrancy. Clear both inputs: whichever is hidden must not resurrect
        // the draft on the next mode switch.
        if self.pending_clear_input {
            self.pending_clear_input = false;
            for input in [&self.input, &self.compact_input] {
                input.update(cx, |s, cx| s.set_value("", window, cx));
            }
        }
        // Flush pending notices as toasts: notice sources (session IO
        // callbacks) run without a Window; render is where one appears.
        if let Some(msg) = self.notice.take() {
            window.push_notification(Notification::error(msg), cx);
        }
        if self.compact {
            return self
                .render_compact(f32::from(window.viewport_size().width), cx)
                .into_any_element();
        }
        let streaming = self.streaming.is_some();

        // ---- header ----
        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("AI无界"),
            )
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        // Collapse back to the compact bottom bar.
                        Button::new("chat-collapse")
                            .small()
                            .ghost()
                            .label("收起")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.set_compact(true, window, cx)
                            })),
                    )
                    .child(
                        Button::new("chat-new")
                            .small()
                            .ghost()
                            .label("新建")
                            .on_click(cx.listener(|this, _, _, cx| this.clear_chat(cx))),
                    ),
            );

        // Notices now surface as app toasts (flushed at the top of render);
        // no in-panel bar anymore.

        // ---- messages ----
        // gpui-component's transcript list. A virtual list: only the rows near
        // the viewport are built, each on demand from the panel (whose entity
        // is free again by the time the list lays rows out). The list follows
        // its tail while the reader is at the bottom, leaves them in place
        // once they scroll up, and there offers a jump back to the latest row.
        let panel = cx.weak_entity();
        let messages_area: AnyElement = if self.messages.is_empty() && !streaming {
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .child(
                    Empty::new().header(
                        EmptyHeader::new()
                            .media(
                                EmptyMedia::new()
                                    .with_variant(EmptyMediaVariant::Icon)
                                    .child(Icon::new(IconName::Bot)),
                            )
                            .title(EmptyTitle::new().child("描述你的想法，AI 来画"))
                            .description(
                                EmptyDescription::new()
                                    .child("例如「画一个登录流程图」，AI 会直接把它画到画布上。"),
                            ),
                    ),
                )
                .into_any_element()
        } else {
            let scroller = self.scroller.clone();
            MessageScroller::new("ai-messages", scroller, move |index, window, cx| {
                panel
                    .update(cx, |panel, cx| panel.render_row(index, window, cx))
                    .unwrap_or_else(|_| div().into_any_element())
            })
            .with_jump_button_label("回到最新")
            // The list carries its padding on its rows (a list that pads
            // itself reports a scroll range short of its end), so the inset
            // goes to the list style and the gap to every row but the last.
            .with_list_style(
                StyleRefinement::default()
                    .px(px(TRANSCRIPT_INSET))
                    .pt(px(TRANSCRIPT_INSET))
                    .pb(px(TRANSCRIPT_INSET - TRANSCRIPT_GAP)),
            )
            .with_row_style(StyleRefinement::default().pb(px(TRANSCRIPT_GAP)))
            .flex_1()
            .min_w_0()
            .into_any_element()
        };

        // ---- error bar ----
        // The kit's error alert as a full-width banner above the input. The
        // reader can dismiss it; the next message clears it anyway.
        let error_bar: AnyElement = match &self.error {
            Some(err) => Alert::error("chat-error", err.clone())
                .small()
                .banner()
                .border_0()
                .text_xs()
                .on_close(cx.listener(|this, _, _, cx| {
                    this.error = None;
                    cx.notify();
                }))
                .into_any_element(),
            None => div().into_any_element(),
        };

        // ---- input area ----
        // A single bordered box containing the multi-line Input (auto-grows) and
        // a bottom toolbar row inside the box. The send button is an icon via
        // gpui-component's Button.
        let streaming_now = streaming;
        let model_name = self.settings.model.clone();
        let reasoning_control = self.reasoning_control(cx);

        // Send/stop icon button (gpui-component Button).
        let send_btn = Button::new("send-btn")
            .icon(if streaming_now {
                IconName::Close
            } else {
                IconName::ArrowUp
            })
            .small()
            .primary()
            .on_click(cx.listener(move |this, _, _window, cx| {
                if streaming_now {
                    this.stop_streaming(cx);
                } else {
                    this.send_message(cx);
                }
            }));

        // Bottom toolbar row (inside the input box): model label | spacer |
        // reasoning | send icon. Pinned to the bottom-right inside the box.
        // The model label opens the app-wide settings page (the model settings
        // used to live here; they moved to 设置 → AI 模型).
        let toolbar = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .px(px(6.0))
            .py(px(4.0))
            .child(
                // A quiet kit button: the model's name, opening the settings
                // page where the model is chosen. The name is its label, so
                // that is what it is announced as — not its tooltip.
                Button::new("model-label")
                    .xsmall()
                    .ghost()
                    .text_color(theme.muted_foreground)
                    .label(format!("模型: {model_name}"))
                    .tooltip("在设置里更换模型")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.board
                            .update(cx, |board, cx| board.open_settings(window, cx))
                            .ok();
                    })),
            )
            .child(div().flex_1())
            .child(reasoning_control)
            .child(send_btn);

        // The input box: a single bordered container holding the multi-line
        // Input (which fills the space) and the toolbar pinned to the bottom
        // *inside* the box.
        let input_area = div()
            .flex()
            .flex_col()
            .mx_3()
            .mb_2()
            .mt_1()
            .bg(theme.popover)
            .border_1()
            .border_color(theme.border)
            .rounded_lg()
            .child(Textarea::new(&self.input).appearance(false))
            .child(toolbar);

        // --- Resizable left edge ---
        // Use GPUI's drag system rather than raw mouse-move on the panel: a
        // drag is captured globally, so the resize keeps tracking even when the
        // pointer leaves the (shrinking/growing) panel — which is what made the
        // earlier attempt stutter and drop.
        //
        // Width math is stateless: the panel is docked to the window's right
        // edge, so the desired width is simply (window right edge - pointer x).
        // No need to remember the drag's start position, which avoids drift.
        //
        // The handle is an absolute child of the (positioned) panel, anchored
        // to the left edge with top_0/bottom_0 + left_0. Kept to a slim 4px so
        // it sits just inside the border without eating panel content.
        let resize_handle = div()
            .id("ai-resize-handle")
            .absolute()
            .top_0()
            .bottom_0()
            .left_0()
            .w(px(4.0))
            .cursor(CursorStyle::ResizeLeftRight)
            .hover(|s| s.bg(theme.primary).opacity(0.12))
            .on_drag(ResizeDrag, |_v, _offset, _w, cx| {
                // The drag value only exists to drive on_drag_move; the width
                // is computed from the live pointer in on_drag_move.
                cx.new(|_| ResizeDrag)
            });

        // on_drag_move fires globally while the resize drag is active.
        let panel_mv = cx.weak_entity();

        div()
            .absolute()
            .top_0()
            .bottom_0()
            .right_0()
            .w(px(self.width))
            .bg(theme.background)
            .border_l_1()
            .border_color(theme.border)
            .shadow_lg()
            .flex()
            .flex_col()
            .on_drag_move::<ResizeDrag>(move |event, window, cx| {
                // Desired width = distance from the pointer to the window's
                // right edge (the panel is right-docked). Both values are in
                // *window/content* coordinates: mouse event positions are
                // relative to the window origin, and viewport_size() is the
                // window's drawable size in the same space. (Don't use
                // window.bounds() - that's in screen coordinates.)
                let win_right = f32::from(window.viewport_size().width);
                let pointer_x = f32::from(event.event.position.x);
                let w = (win_right - pointer_x).clamp(MIN_WIDTH, MAX_WIDTH);
                panel_mv
                    .update(cx, |this, cx| {
                        let delta = w - this.width;
                        if delta.abs() > 0.01 {
                            this.width = w;
                            // Keep the canvas's centered content centered as
                            // the panel grows/shrinks: the right-docked panel
                            // moves the visible canvas center by delta/2, so pan
                            // the board camera by -delta/2 to follow it. This
                            // matches the shift applied on open/close.
                            this.board
                                .update(cx, |board, cx| {
                                    // Refresh the board's width cache while we
                                    // hold the panel lease (a board-side read of
                                    // this panel right now would panic).
                                    board.note_ai_panel_width(w, cx);
                                    board.camera.pan_by_screen(px(-delta / 2.0), px(0.0));
                                    cx.notify();
                                })
                                .ok();
                            cx.notify();
                        }
                    })
                    .ok();
            })
            // Pointer shielding for the canvas is handled in the board itself
            // (BoardView::over_ai_panel + early-returns in the canvas mouse/
            // scroll handlers), NOT via stop_propagation here. GPUI dispatches
            // all mouse listeners — element handlers and the window-level
            // on_mouse_event callbacks that TextView uses for text selection —
            // through one shared loop that breaks on stop_propagation, so a
            // panel-root mouse handler would abort that loop before TextView's
            // selection listeners run, making message text impossible to
            // select. Doing the shielding geometrically on the canvas side
            // avoids that entirely while still keeping the canvas from stealing
            // focus / panning / zooming under the panel.
            //
            // NOTE: there is also intentionally NO `.on_key_down`
            // stop-propagation. On Windows, GPUI generates the WM_CHAR that
            // delivers typed characters to a focused TextField ONLY if the
            // WM_KEYDOWN is left unhandled (propagate=true). A blanket
            // `on_key_down` → stop_propagation would mark the key "handled" and
            // suppress TranslateMessage, so no character would ever reach
            // `replace_text_in_range` — every input field would show a caret
            // but accept no typing. Canvas tool shortcuts are already disabled
            // while a text field has focus via the "Board && !TextInput" key
            // context (see main.rs), so this guard is unnecessary.
            .child(resize_handle)
            .child(header)
            .child(messages_area)
            .child(error_bar)
            .child(input_area)
            .into_any_element()
    }
}

impl AiPanel {
    /// Reasoning-effort control (低/中/高) for the docked panel's toolbar:
    /// the kit's segmented toggle group. The compact bar uses a popover
    /// instead ([`Self::render_reasoning_picker`]).
    fn reasoning_control(&self, cx: &mut Context<Self>) -> ToggleGroup {
        let mut group = ToggleGroup::new("reasoning-group")
            .single()
            .segmented()
            .outline()
            // As tall as the send button beside it, so neither dwarfs the
            // other.
            .small()
            .accessibility_label("推理强度");
        for (ix, level) in REASONING_LEVELS.into_iter().enumerate() {
            group = group.child(
                Toggle::new(ElementId::named_usize("reasoning", ix))
                    .label(level.label())
                    .tooltip(format!("推理强度：{}", level.label()))
                    .checked(self.reasoning == level),
            );
        }
        group.on_click(cx.listener(|this, next: &Vec<bool>, _, cx| {
            // Clicking the level already in use clears the group's selection;
            // the level itself does not change.
            if let Some(ix) = only_checked(next) {
                this.set_reasoning(REASONING_LEVELS[ix], cx);
            }
        }))
    }

    /// The compact bar's reasoning control: the kit `Popover` hanging from a
    /// button that shows the current level. The options pick directly — no
    /// cycling through levels.
    fn render_reasoning_picker(&mut self, cx: &mut Context<Self>) -> Popover {
        let current = self.reasoning;
        let trigger = Button::new("reasoning-picker")
            .small()
            .ghost()
            .h_7()
            .label(current.label())
            .tooltip("推理强度")
            .aria_expanded(self.reasoning_popup_open);
        let weak = cx.weak_entity();
        Popover::new("reasoning-popover")
            .trigger(trigger)
            .anchor(Anchor::TopRight)
            .offset(px(6.0))
            .open(self.reasoning_popup_open)
            .on_open_change(cx.listener(|this, open: &bool, _, cx| {
                this.reasoning_popup_open = *open;
                cx.notify();
            }))
            .content(move |_, _, _| {
                let mut options = v_flex().gap_0p5().p_1().w_12();
                for (ix, level) in REASONING_LEVELS.into_iter().enumerate() {
                    let weak_pick = weak.clone();
                    options = options.child(
                        Toggle::new(ElementId::named_usize("reasoning-opt", ix))
                            .small()
                            .w_full()
                            .label(level.label())
                            .checked(current == level)
                            .on_click(move |on, _, cx| {
                                weak_pick
                                    .update(cx, |this, cx| {
                                        this.reasoning_popup_open = false;
                                        // Picking the level already in use
                                        // only closes the popover.
                                        if *on {
                                            this.set_reasoning(level, cx);
                                        }
                                        cx.notify();
                                    })
                                    .ok();
                            }),
                    );
                }
                options
            })
    }

    /// The compact conversation form: a floating bottom-center input bar with
    /// a single status line above it (streaming tail / tool in flight / last
    /// reply / error). The agent's actions unfold on the canvas — watching
    /// the board is the point; the full transcript lives one toggle away.
    fn render_compact(&mut self, win_w: f32, cx: &mut Context<Self>) -> Div {
        let theme = crate::theme::chrome(cx);
        let streaming = self.streaming.is_some();
        let reasoning_control = self.render_reasoning_picker(cx);

        // The bar centers over the canvas area (window minus the open
        // explorer), so its adaptive width must fit that span, not the window.
        let explorer_w = self
            .board
            .upgrade()
            .map(|b| b.read(cx).explorer_reserved_width())
            .unwrap_or(0.0);
        let span = win_w - explorer_w;

        // Send/stop: the same primary Button the docked panel uses, so the
        // two input surfaces read identically (blue arrow idle, stop while
        // streaming).
        let send_btn = Button::new("send-btn-compact")
            .icon(if streaming {
                IconName::Close
            } else {
                IconName::ArrowUp
            })
            .small()
            .primary()
            .on_click(cx.listener(move |this, _, _window, cx| {
                if streaming {
                    this.stop_streaming(cx);
                } else {
                    this.send_message(cx);
                }
            }));

        // Expand back to the docked chat panel (the mic-icon slot in the
        // reference layout).
        let expand_btn = Button::new("chat-mode-expand")
            .small()
            .ghost()
            .h_7()
            .icon(Icon::new(IconName::PanelRightOpen))
            .text_color(theme.muted_foreground)
            .tooltip("展开对话面板")
            .on_click(cx.listener(|this, _, window, cx| this.set_compact(false, window, cx)));

        let bar = div()
            .w(px(compact_bar_width(span)))
            .max_w_full()
            // Translucent surface to match the board's floating chrome
            // (toolbar / zoom / page bars) — the canvas shows through
            // faintly. Follows the theme in both light and dark modes.
            .bg(theme.popover.opacity(0.7))
            .border_1()
            .border_color(theme.border.opacity(0.6))
            .rounded_full()
            .shadow_lg()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .px_3()
            .py_1()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    // No pinned height here: the input's auto_grow(1, 4) sizes
                    // itself — one line at rest, up to four when typing (the
                    // pill grows with it), internal scroll beyond. Pinning a
                    // one-line box instead would silently hide lines 2+ (see
                    // the compact_input field doc).
                    // gpui-component gives the input root a default 8px
                    // vertical padding (input_py); without zeroing it the
                    // text line paints 8px low inside the pill.
                    .child(Textarea::new(&self.compact_input).appearance(false).py_0()),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1p5()
                    .child(reasoning_control)
                    .child(expand_btn)
                    .child(send_btn),
            );

        // Center over the canvas area, not the whole window: the toolbar
        // centers over the space left of the explorer (and right of the
        // docked panel — impossible here, compact mode has no dock), and the
        // bar must shift with it or the two centers drift apart.
        let wrapper = div()
            .absolute()
            .bottom_0()
            .left(px(explorer_w))
            .right_0()
            .flex()
            .flex_col()
            .items_center()
            .gap_1()
            .pb_3()
            .px_3();
        match self.compact_status_line(span, cx) {
            Some(line) => wrapper.child(line).child(bar),
            None => wrapper.child(bar),
        }
    }

    /// The one line above the compact bar: the streaming tail (reasoning /
    /// tool / text), then the last reply once done, with errors and panel
    /// notices taking precedence. None = keep the canvas clean.
    fn compact_status_line(&mut self, span: f32, cx: &mut Context<Self>) -> Option<AnyElement> {
        let theme = crate::theme::chrome(cx);
        let (text, color) = if let Some(err) = &self.error {
            (err.clone(), theme.danger)
        } else if let Some(notice) = &self.notice {
            (notice.clone(), theme.danger)
        } else if let Some(stream) = &self.streaming {
            (
                streaming_status_text(&stream.steps, &stream.buffer),
                theme.foreground,
            )
        } else {
            // Idle: keep the last reply visible (tail) until the next send.
            let last = self.messages.last()?;
            if last.role != "assistant" || last.content.trim().is_empty() {
                return None;
            }
            (tail_chars(&last.content, 64), theme.muted_foreground)
        };
        Some(
            div()
                .w(px(compact_bar_width(span)))
                .max_w_full()
                .px_1()
                .text_xs()
                .text_color(color)
                .child(div().truncate().child(text))
                .into_any_element(),
        )
    }
}

/// The compact bar's streaming status text: the agent's CURRENT activity.
/// `steps` is in execution order, so the last step is what is happening
/// right now. A trailing Reasoning step means the model is mid-thought —
/// its tail shows even if narration text (`buffer`) arrived earlier in the
/// turn. Drawing agents narrate first ("马上开画…") and then think between
/// tool calls; a buffer-first priority hid every one of those reasoning
/// rounds — the user never saw the thinking once any text had streamed.
fn streaming_status_text(steps: &[super::client::AssistantStep], buffer: &str) -> String {
    if let Some(step) = steps.last() {
        match step {
            super::client::AssistantStep::Reasoning { text } => {
                if text.trim().is_empty() {
                    "思考中…".to_string()
                } else {
                    tail_chars(text, 64)
                }
            }
            super::client::AssistantStep::Tool { name, .. } => {
                format!("正在调用工具：{}", tool_label(name))
            }
            super::client::AssistantStep::Text { text } => {
                if text.trim().is_empty() {
                    "生成中…".to_string()
                } else {
                    tail_chars(text, 64)
                }
            }
        }
    } else if !buffer.trim().is_empty() {
        // Text deltas can land ahead of the flush that creates the Text
        // step; mirror them here so the tail never stalls.
        tail_chars(buffer, 64)
    } else {
        "正在思考…".to_string()
    }
}

/// Last `n` characters of `s`, newlines flattened so it reads as one line.
fn tail_chars(s: &str, n: usize) -> String {
    let one_line: String = s
        .trim()
        .chars()
        .map(|c| if c == '\n' { ' ' } else { c })
        .collect();
    let chars: Vec<char> = one_line.chars().collect();
    if chars.len() <= n {
        one_line
    } else {
        chars[chars.len() - n..].iter().collect()
    }
}

impl AiPanel {
    /// Render one step of the live streaming bubble. `default_open` is true for
    /// the reasoning step that is currently being streamed into.
    fn render_stream_step(
        &self,
        idx: usize,
        item: &super::client::AssistantStep,
        default_open: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = crate::theme::chrome(cx);
        match item {
            super::client::AssistantStep::Reasoning { text } => {
                // Live reasoning defaults open while streaming, closed after.
                let open = self.open_stream_steps.contains(&idx) ^ default_open;
                // Collapsed = header only (no body). Expanded = text in a
                // height-capped, internally scrolling box. While actively
                // streaming, use plain_body (instant SharedString, pinned to
                // its bottom); once done, use styled_body (selectable
                // markdown, manual scroll).
                let body: Option<AnyElement> = if open {
                    if default_open {
                        Some(
                            plain_body(
                                StyledBodyKind::Reasoning,
                                text.clone(),
                                &self.live_reasoning_scroll,
                                cx.entity_id(),
                                cx,
                            )
                            .into_any_element(),
                        )
                    } else {
                        Some(
                            styled_body(
                                "reasoning-body",
                                idx,
                                StyledBodyKind::Reasoning,
                                text.clone(),
                                cx.entity_id(),
                                window,
                                cx,
                            )
                            .into_any_element(),
                        )
                    }
                } else {
                    // Collapsed: no body shown.
                    None
                };
                step_toggle(
                    ElementId::named_usize("reasoning-toggle", idx),
                    format!("reasoning-header-{idx}"),
                    Some(IconName::Bot),
                    "思考过程",
                    open,
                    theme.muted_foreground,
                    None,
                    cx.listener(move |this, _, _, cx| {
                        if this.open_stream_steps.contains(&idx) {
                            this.open_stream_steps.remove(&idx);
                        } else {
                            this.open_stream_steps.insert(idx);
                        }
                        cx.notify();
                    }),
                    body,
                    cx,
                )
                .into_any_element()
            }
            super::client::AssistantStep::Tool {
                name,
                args,
                done,
                error,
                result,
                text_edit,
                ..
            } => {
                // Each tool call is its own full-width expandable step - like a
                // reasoning panel, but with a tool label + status glyph. The
                // header's icon/verb/color identify add/modify/delete/query;
                // the status glyph distinguishes pending / done / failed.
                let open = self.open_stream_steps.contains(&idx);
                let body_text = tool_body_text(name, args, result, *error);
                // Success stays silent — a long drawing session reads calmer
                // without a column of green ticks. Only pending / failed mark.
                let status = if !*done {
                    Some(("…", theme.muted_foreground))
                } else if *error {
                    Some(("✕", theme.danger))
                } else {
                    None
                };
                let title = tool_header(name, args);
                let title_color = theme.foreground;
                step_toggle(
                    ElementId::named_usize("tool-toggle", idx),
                    format!("tool-header-{idx}"),
                    Some(tool_op(name).glyph()),
                    title,
                    open,
                    title_color,
                    status.map(|(g, c)| div().text_color(c).child(g)),
                    cx.listener(move |this, _, _, cx| {
                        if this.open_stream_steps.contains(&idx) {
                            this.open_stream_steps.remove(&idx);
                        } else {
                            this.open_stream_steps.insert(idx);
                        }
                        cx.notify();
                    }),
                    open.then(|| {
                        tool_body(
                            styled_body(
                                "tool-body",
                                idx,
                                StyledBodyKind::Tool,
                                body_text,
                                cx.entity_id(),
                                window,
                                cx,
                            ),
                            // The streaming row is about to be the next stored
                            // message; key the view by that position, so it is
                            // the same view before and after the move.
                            text_edit.as_ref().filter(|_| !*error).map(|edit| {
                                self.text_edit_diff((self.messages.len(), idx), edit, window, cx)
                            }),
                        )
                    }),
                    cx,
                )
                .into_any_element()
            }
            // Text steps: inline rendered, not collapsible. `default_open` carries
            // the "is this the active streaming text step" flag — when true we
            // append the ▍ cursor and render as plain text for instant flush.
            // When not active (a completed text step), use TextView::markdown
            // for selectable, formatted rendering.
            super::client::AssistantStep::Text { text } => {
                if default_open {
                    // Active streaming: plain SharedString, instant display.
                    div().text_sm().child(format!("{text}▍")).into_any_element()
                } else {
                    // Completed: selectable markdown.
                    div()
                        .text_sm()
                        .child(
                            TextView::markdown(
                                ElementId::named_usize("ai-stream-text", idx),
                                text.clone(),
                            )
                            .selectable(true),
                        )
                        .into_any_element()
                }
            }
        }
    }

    /// Render one step of a completed assistant message. All steps default to
    /// collapsed once streaming ends; the user can expand any of them.
    fn render_done_step(
        &self,
        msg_idx: usize,
        step_idx: usize,
        item: &super::client::AssistantStep,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = crate::theme::chrome(cx);
        let key = (msg_idx, step_idx);
        match item {
            super::client::AssistantStep::Reasoning { text } => {
                let open = self.open_done_steps.contains(&key);
                step_toggle(
                    ElementId::named_usize("reasoning-toggle-done", msg_idx * 100000 + step_idx),
                    format!("reasoning-header-done-{msg_idx}-{step_idx}"),
                    Some(IconName::Bot),
                    "思考过程",
                    open,
                    theme.muted_foreground,
                    None,
                    cx.listener(move |this, _, _, cx| {
                        if this.open_done_steps.contains(&key) {
                            this.open_done_steps.remove(&key);
                        } else {
                            this.open_done_steps.insert(key);
                        }
                        cx.notify();
                    }),
                    open.then(|| {
                        styled_body(
                            "reasoning-body-done",
                            msg_idx * 100000 + step_idx,
                            StyledBodyKind::Reasoning,
                            text.clone(),
                            cx.entity_id(),
                            window,
                            cx,
                        )
                    }),
                    cx,
                )
                .into_any_element()
            }
            super::client::AssistantStep::Tool {
                name,
                args,
                done,
                error,
                result,
                text_edit,
                ..
            } => {
                let open = self.open_done_steps.contains(&key);
                let body_text = tool_body_text(name, args, result, *error);
                // Success stays silent — a long drawing session reads calmer
                // without a column of green ticks. Only pending / failed mark.
                let status = if !*done {
                    Some(("…", theme.muted_foreground))
                } else if *error {
                    Some(("✕", theme.danger))
                } else {
                    None
                };
                let title = tool_header(name, args);
                let title_color = theme.foreground;
                step_toggle(
                    ElementId::named_usize("tool-toggle-done", msg_idx * 100000 + step_idx),
                    format!("tool-header-done-{msg_idx}-{step_idx}"),
                    Some(tool_op(name).glyph()),
                    title,
                    open,
                    title_color,
                    status.map(|(g, c)| div().text_color(c).child(g)),
                    cx.listener(move |this, _, _, cx| {
                        if this.open_done_steps.contains(&key) {
                            this.open_done_steps.remove(&key);
                        } else {
                            this.open_done_steps.insert(key);
                        }
                        cx.notify();
                    }),
                    open.then(|| {
                        tool_body(
                            styled_body(
                                "tool-body-done",
                                msg_idx * 100000 + step_idx,
                                StyledBodyKind::Tool,
                                body_text,
                                cx.entity_id(),
                                window,
                                cx,
                            ),
                            // A failed call changed nothing on the board.
                            text_edit.as_ref().filter(|_| !*error).map(|edit| {
                                self.text_edit_diff((msg_idx, step_idx), edit, window, cx)
                            }),
                        )
                    }),
                    cx,
                )
                .into_any_element()
            }
            // Text steps: inline rendered, selectable, not collapsible.
            super::client::AssistantStep::Text { text } => div()
                .text_sm()
                .child(self.reply_text(
                    ElementId::named_usize("ai-msg-text", msg_idx * 100000 + step_idx),
                    msg_idx,
                    text,
                    cx,
                ))
                .into_any_element(),
        }
    }

    /// Row `index` of the transcript: a stored message, or — past the last
    /// one — the reply currently streaming in.
    fn render_row(&self, index: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        match self.messages.get(index) {
            Some(msg) => self
                .render_message(index, msg, window, cx)
                .into_any_element(),
            None => self.render_streaming(window, cx).into_any_element(),
        }
    }

    /// The transcript row for the reply in flight: a single agent step bubble
    /// that evolves as the stream progresses. The model's work is shown as an
    /// ordered sequence of steps — reasoning chunks and tool calls interleaved
    /// in the order they actually happened — so the "think → tool → think →
    /// tool → answer" loop reads like a person narrating their work.
    fn render_streaming(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let theme = crate::theme::chrome(cx);
        let Some(s) = &self.streaming else {
            return div();
        };
        let mut step = div().flex().flex_col().gap_1().w_full().px_1().py_1();

        // While no content has arrived yet, show a bot "思考中…" whose text
        // shimmers (gpui-component's ShimmerText).
        let has_content = !s.steps.is_empty() || !s.buffer.is_empty();
        if !has_content {
            step = step.child(
                div()
                    .flex()
                    .flex_row()
                    .gap_1()
                    .items_center()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(
                        div()
                            .w(px(14.0))
                            .h(px(14.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(Icon::new(IconName::Bot)),
                    )
                    .child(ShimmerText::new("思考中…")),
            );
        }

        // Render each step in order — reasoning, tool calls, and text are all
        // individual, independently expandable steps (no grouping). This
        // makes the "think → tool → think → tool" rhythm visible: each tool
        // call is its own full-width step like a reasoning block, not folded
        // into a compact chip row.
        for (i, item) in s.steps.iter().enumerate() {
            let is_last = i + 1 == s.steps.len();
            let default_open = match item {
                super::client::AssistantStep::Reasoning { .. } => is_last && s.reasoning_active,
                super::client::AssistantStep::Text { .. } => {
                    // Text steps are rendered inline by render_stream_step;
                    // pass the streaming cursor flag via default_open.
                    is_last && !s.buffer.is_empty()
                }
                _ => false,
            };
            step = step.child(self.render_stream_step(i, item, default_open, window, cx));
        }

        step
    }

    fn render_message(
        &self,
        idx: usize,
        msg: &ChatMessage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let is_user = msg.role == "user";
        let content = msg.content.clone();
        let steps = msg.normalized_steps();

        // For assistant messages with reasoning/tool steps, render them inside
        // a step bubble (same style as the streaming step) so the thinking
        // process and tools survive after streaming completes, in order.
        if !is_user && !steps.is_empty() {
            let mut step = div().flex().flex_col().gap_1().w_full().px_1().py_1();

            // Consecutive tool runs collapse into one quiet summary row
            // ("画布操作 · 15 步") that expands to the individual steps —
            // a long drawing session otherwise floods the conversation with
            // near-identical rows. Single tools and other steps render as-is.
            let mut i = 0;
            let mut group_ord = 0usize;
            while i < steps.len() {
                let mut j = i;
                if matches!(steps[i], super::client::AssistantStep::Tool { .. }) {
                    while j < steps.len()
                        && matches!(steps[j], super::client::AssistantStep::Tool { .. })
                    {
                        j += 1;
                    }
                }
                if j - i >= 2 {
                    step = step.child(self.render_tool_group(
                        idx,
                        group_ord,
                        i,
                        &steps[i..j],
                        window,
                        cx,
                    ));
                    group_ord += 1;
                } else {
                    step = step.child(self.render_done_step(idx, i, &steps[i], window, cx));
                }
                i = j.max(i + 1);
            }

            // Text response: render content as a final text block iff the steps
            // didn't already carry inline Text steps (legacy messages, or turns
            // where the model only replied with text and no reasoning/tools).
            let has_text_step = steps
                .iter()
                .any(|s| matches!(s, super::client::AssistantStep::Text { .. }));
            if !has_text_step {
                // NB: a distinct id namespace from the "ai-msg-text" used by
                // Text steps above — TextView keys its parsed-content state by
                // ElementId, and msg_idx*100000+step_idx can numerically
                // collide with a plain message index.
                step = step.child(div().text_sm().child(self.reply_text(
                    ElementId::named_usize("ai-msg-content", idx),
                    idx,
                    &content,
                    cx,
                )));
            }
            if self.quote.as_ref().is_some_and(|(at, _)| *at == idx) {
                // In a row, the offer keeps the width of its label; alone in
                // the step column it would stretch across it.
                step = step.child(h_flex().child(quote_button(idx, cx)));
            }

            return step.into_any_element();
        }

        self.message_bubble(idx, &msg.role, &content, cx)
            .into_any_element()
    }

    /// Collapsed summary of a run of consecutive tool calls: one quiet row
    /// ("画布操作 · N 步", red failure count when any) that expands to the
    /// individual step rows. Keeps long drawing sessions readable.
    fn render_tool_group(
        &self,
        msg_idx: usize,
        group_ord: usize,
        base_idx: usize,
        steps: &[super::client::AssistantStep],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = crate::theme::chrome(cx);
        // Group keys live above any real step index in the same namespace.
        let key = (msg_idx, 90_000 + group_ord);
        let open = self.open_done_steps.contains(&key);
        let errs = steps
            .iter()
            .filter(|s| matches!(s, super::client::AssistantStep::Tool { error: true, .. }))
            .count();
        let trailing =
            (errs > 0).then(|| div().text_color(theme.danger).child(format!("{errs} 失败")));
        let body = open.then(|| {
            let mut col = div().flex().flex_col().gap_1().pl_3();
            for (n, item) in steps.iter().enumerate() {
                col = col.child(self.render_done_step(msg_idx, base_idx + n, item, window, cx));
            }
            col
        });
        step_toggle(
            ElementId::named_usize("tool-group-toggle", msg_idx * 100000 + group_ord),
            format!("tool-group-header-{msg_idx}-{group_ord}"),
            Some(IconName::Frame),
            format!("画布操作 · {} 步", steps.len()),
            open,
            theme.muted_foreground,
            trailing,
            cx.listener(move |this, _, _, cx| {
                if this.open_done_steps.contains(&key) {
                    this.open_done_steps.remove(&key);
                } else {
                    this.open_done_steps.insert(key);
                }
                cx.notify();
            }),
            body,
            cx,
        )
        .into_any_element()
    }
}

impl AiPanel {
    /// One message without steps — a user's message, or a reply that is plain
    /// text — as the kit's `Message` row. A user's text sits in a bubble at
    /// the trailing edge; a reply's runs the full width with no card behind
    /// it, and offers 「引用追问」 while the reader has a selection in it.
    fn message_bubble(
        &self,
        idx: usize,
        role: &str,
        content: &str,
        cx: &mut Context<Self>,
    ) -> Message {
        let is_user = role == "user";
        let id = if is_user {
            ElementId::named_usize("ai-msg-user", idx)
        } else {
            ElementId::named_usize("ai-msg-plain", idx)
        };
        let mut message = Message::new()
            .id(id.clone())
            .role(Role::ListItem)
            .alignment(if is_user {
                MessageAlignment::End
            } else {
                MessageAlignment::Start
            });
        if is_user {
            message = message.content(
                MessageContent::new().bubble(
                    Bubble::new()
                        .with_variant(BubbleVariant::Secondary)
                        .max_w(px(360.0))
                        .child(TextView::markdown(id, content.to_string()).selectable(true)),
                ),
            );
        } else {
            let mut body = MessageContent::new().child(self.reply_text(id, idx, content, cx));
            if self.quote.as_ref().is_some_and(|(at, _)| *at == idx) {
                body = body.child(h_flex().child(quote_button(idx, cx)));
            }
            message = message.content(body);
        }
        message
    }

    /// A stored reply's text: selectable, and parsed by a state the panel
    /// owns rather than one the text view keeps to itself. That lets the
    /// panel stand a skeleton in while a long reply is still parsed in the
    /// background (its height is not final until then), and hear where the
    /// reader's selection settles, so the message can offer to quote it.
    /// `idx` is the message the text belongs to.
    fn reply_text(
        &self,
        id: ElementId,
        idx: usize,
        text: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // The lookup's borrow ends before the arm that inserts runs.
        let known = self.reply_states.borrow().get(&id).cloned();
        let state = match known {
            Some(state) => state.clone(),
            None => {
                let state = cx.new(|cx| TextViewState::markdown(text, cx));
                self.reply_states
                    .borrow_mut()
                    .insert(id.clone(), state.clone());
                state
            }
        };
        state.update(cx, |state, cx| state.set_text(text, cx));
        // The state notifies once the parse lands, which brings this row
        // back with the text in place of the skeleton.
        if state.read(cx).is_parsing() {
            return v_flex()
                .w_full()
                .py_1p5()
                .gap_2()
                .child(Skeleton::new().w(relative(0.92)).h_5())
                .child(Skeleton::new().w(relative(0.78)).h_5())
                .child(Skeleton::new().w(relative(0.45)).h_5())
                .into_any_element();
        }
        let weak = cx.weak_entity();
        gpui_base::text::TextView::new(&state)
            // The full width of its row, as a reply's text has always run:
            // the kit's message content keeps its children to their own
            // width, which would leave a code block hugging its lines.
            .w_full()
            .selectable(true)
            .on_selection_change(move |selection, _, cx| {
                let selected = selection
                    .map(|selection| selection.text.trim().to_string())
                    .filter(|text| !text.is_empty());
                weak.update(cx, |this, cx| {
                    let next = selected.map(|text| (idx, text));
                    if this.quote != next {
                        this.quote = next;
                        cx.notify();
                    }
                })
                .ok();
            })
            .into_any_element()
    }

    /// Put the selected reply text into the input as a quoted block, ready
    /// for the follow-up question, and focus the input.
    fn quote_into_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, text)) = self.quote.take() else {
            return;
        };
        let mut block = String::new();
        for line in text.lines() {
            block.push_str("> ");
            block.push_str(line);
            block.push('\n');
        }
        block.push('\n');
        let input = self.active_input().clone();
        input.update(cx, |input, cx| {
            input.insert(block, window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    /// The before/after of a text edit, as the kit's diff view: a patch of
    /// the text's lines for an edit, the bare headers for inserted text —
    /// which the view takes as its cue to show the text under a 「新插入」
    /// notice. The view's state is built once per step and kept.
    fn text_edit_diff(
        &self,
        key: (usize, usize),
        edit: &TextEdit,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // The lookup's borrow ends before the arm that inserts runs.
        let known = self.diff_states.borrow().get(&key).cloned();
        let state = match known {
            Some(state) => state.clone(),
            None => {
                let patch = match &edit.old {
                    Some(old) => text_edit_patch(old, &edit.new),
                    None => text_insert_patch(),
                };
                let files = DiffFile::parse(&patch).unwrap_or_default();
                // Character by character: a line of Chinese has no words
                // for a word-level comparison to find.
                let state = cx.new(|cx| {
                    DiffState::new(files, cx).with_inline_unit(Some(DiffInlineUnit::Character))
                });
                self.diff_states.borrow_mut().insert(key, state.clone());
                state
            }
        };
        let mut diff = Diff::new(&state)
            // Canvas text is prose: no syntax colours, and no header pinned
            // over a view that is only as tall as what it shows.
            .syntax_highlight(false)
            .sticky_header(false)
            .hunk_separator(DiffHunkSeparator::Simple)
            .mt_1()
            .h(text_edit_view_height(edit, window, cx));
        if edit.old.is_none() {
            let text = edit.new.clone();
            diff = diff.notice(move |_, _, cx| Some(insert_notice(&text, cx)));
        }
        diff.into_any_element()
    }
}

/// What the diff view shows for text the op inserted, in place of rows: the
/// text itself, under a label. Every line is a 20px row of its own, so an
/// empty one still takes its place and the view can be sized for it.
fn insert_notice(text: &str, cx: &App) -> impl IntoElement {
    let theme = crate::theme::chrome(cx);
    fn row(child: impl IntoElement) -> Div {
        div().h_5().flex().items_center().child(child)
    }
    v_flex()
        .w_full()
        .px_3()
        .py_2()
        .gap_0p5()
        .text_sm()
        .text_color(theme.foreground)
        .child(row(div()
            .text_xs()
            .text_color(theme.muted_foreground)
            .child("新插入")))
        .children(
            text.split('\n')
                .map(|line| row(div().child(line.to_string()))),
        )
}

/// The offer under a reply the reader selected text in.
fn quote_button(idx: usize, cx: &mut Context<AiPanel>) -> Button {
    Button::new(ElementId::named_usize("quote-followup", idx))
        .xsmall()
        .outline()
        .label("引用追问")
        .tooltip("把选中的内容填进输入框")
        // On mouse-down, not click, and kept from the rest of the tree: a
        // press anywhere else clears the selection, and the button leaves
        // with it — long before the press is released.
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, window, cx| {
                cx.stop_propagation();
                this.quote_into_input(window, cx);
            }),
        )
}

/// The one toggle a single group has checked, if any.
fn only_checked(next: &[bool]) -> Option<usize> {
    next.iter().position(|checked| *checked)
}

/// Map an internal rig tool name to a short Chinese label for the live status.
fn tool_label(name: &str) -> &'static str {
    match name {
        "draw_rectangle" => "矩形",
        "draw_ellipse" => "椭圆",
        "draw_diamond" => "菱形",
        "draw_line" => "直线",
        "draw_arrow" => "箭头",
        "draw_text" => "文本",
        "draw_polygon" => "多边形",
        "draw_mindmap" => "思维导图",
        "set_canvas_background" => "底色",
        "use_skill" => "技能",
        "add_page" => "页面",
        "delete_page" => "页面",
        _ => "图形",
    }
}

/// The kind of canvas operation a tool performs - drives the step header's
/// icon, verb and color so add/modify/delete/query are distinguishable at a
/// glance instead of all reading "✏️ 图形".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ToolOp {
    Add,
    Update,
    Delete,
    Clear,
    Query,
    /// Canvas-level configuration (e.g. set_canvas_background).
    Config,
    /// Scenario-skill spec loading (use_skill).
    Skill,
    Other,
}

fn tool_op(name: &str) -> ToolOp {
    match name {
        "draw_rectangle" | "draw_ellipse" | "draw_diamond" | "draw_line" | "draw_arrow"
        | "draw_text" | "draw_polygon" | "draw_mindmap" => ToolOp::Add,
        "update_element" => ToolOp::Update,
        "delete_element" => ToolOp::Delete,
        "clear_canvas" => ToolOp::Clear,
        "list_elements" => ToolOp::Query,
        "set_canvas_background" => ToolOp::Config,
        "use_skill" => ToolOp::Skill,
        "add_page" => ToolOp::Config,
        "delete_page" => ToolOp::Delete,
        _ => ToolOp::Other,
    }
}

impl ToolOp {
    fn verb(&self) -> &'static str {
        match self {
            ToolOp::Add => "新增",
            ToolOp::Update => "修改",
            ToolOp::Delete => "删除",
            ToolOp::Clear => "清空",
            ToolOp::Query => "查询",
            ToolOp::Config => "设置",
            ToolOp::Skill => "加载",
            ToolOp::Other => "操作",
        }
    }
    /// Monochrome leading glyph per operation — a quiet visual anchor for
    /// each step row now that the emoji icons are gone.
    fn glyph(&self) -> IconName {
        match self {
            ToolOp::Add => IconName::Plus,
            ToolOp::Update => IconName::Replace,
            ToolOp::Delete | ToolOp::Clear => IconName::Delete,
            ToolOp::Query => IconName::Search,
            ToolOp::Config => IconName::Palette,
            ToolOp::Skill => IconName::BookOpen,
            ToolOp::Other => IconName::Settings2,
        }
    }
}

/// Build the step-header title and its color for a tool call. The icon + verb
/// identify the operation type; the trailing detail identifies the target
/// (shape + position for adds, element id for update/delete).
fn tool_header(name: &str, args: &serde_json::Value) -> String {
    let op = tool_op(name);
    let title = match op {
        ToolOp::Add => {
            let label = tool_label(name);
            let preview = tool_chip_preview(name, args);
            if preview.is_empty() {
                format!("{}{}", op.verb(), label)
            } else {
                format!("{}{} {}", op.verb(), label, preview)
            }
        }
        ToolOp::Update => {
            let id = short_id(args);
            let change = update_change_preview(args);
            if change.is_empty() {
                format!("{} #{}", op.verb(), id)
            } else {
                format!("{} #{} {}", op.verb(), id, change)
            }
        }
        ToolOp::Delete if name == "delete_page" => {
            let n = args
                .get("number")
                .and_then(|v| v.as_u64())
                .map(|n| format!("第 {n} 页"))
                .unwrap_or_else(|| "最后一页".to_string());
            format!("{}{}", op.verb(), n)
        }
        ToolOp::Delete => format!("{} #{}", op.verb(), short_id(args)),
        ToolOp::Clear => format!("{}画布", op.verb()),
        ToolOp::Query => format!("{}元素", op.verb()),
        ToolOp::Skill => {
            let skill = args.get("name").and_then(|v| v.as_str()).unwrap_or("?");
            format!("加载技能 {skill}")
        }
        ToolOp::Config | ToolOp::Other => {
            format!("{}{}", op.verb(), tool_label(name))
        }
    };
    title
}

/// Short (8-char) id prefix from a tool's args, if present (draw tools return
/// the full id; update/delete carry it in `id`).
fn short_id(args: &serde_json::Value) -> String {
    args.get("id")
        .and_then(|v| v.as_str())
        .map(|s| s.chars().take(8).collect::<String>())
        .unwrap_or_else(|| "?".to_string())
}

/// What an `update_element` call changes, for the chip: new position and/or
/// new text. Omitted fields come through as null/absent and are skipped.
fn update_change_preview(args: &serde_json::Value) -> String {
    let obj = match args.as_object() {
        Some(o) => o,
        None => return String::new(),
    };
    let x = obj.get("x").and_then(|v| v.as_f64());
    let y = obj.get("y").and_then(|v| v.as_f64());
    let text = obj.get("text").and_then(|v| v.as_str());
    let font_size = obj.get("font_size").and_then(|v| v.as_f64());
    let mut parts = Vec::new();
    if let (Some(x), Some(y)) = (x, y) {
        parts.push(format!("位置 ({x:.0},{y:.0})"));
    }
    if let Some(t) = text {
        let one_line: String = t.chars().filter(|c| *c != '\n').take(10).collect();
        if t.chars().count() > 10 {
            parts.push(format!("文字「{one_line}…」"));
        } else {
            parts.push(format!("文字「{one_line}」"));
        }
    }
    if let Some(fs) = font_size {
        parts.push(format!("字号 {fs:.0}"));
    }
    if let Some(style) = obj.get("style").and_then(|v| v.as_object()) {
        let stroke = color_hex(style.get("stroke")).map(|c| format!("描边 {c}"));
        let fill = color_hex(style.get("fill")).map(|c| format!("填充 {c}"));
        parts.extend([stroke, fill].into_iter().flatten());
    }
    parts.join(" ")
}

/// An expanded tool step's body: its description, and under it — for a text
/// edit that went through — the before/after of the text.
fn tool_body(detail: impl IntoElement, diff: Option<AnyElement>) -> AnyElement {
    match diff {
        Some(diff) => v_flex()
            .w_full()
            .child(detail)
            .child(diff)
            .into_any_element(),
        None => detail.into_any_element(),
    }
}

/// How tall the before/after view must be to show a text edit whole, from
/// what the kit lays out: a 1px border on each side; the file header — 4px
/// above and below one line of its text, and a 1px rule under it; then, per
/// hunk, a 4px divider and one row per line, a row being 1.6× the code
/// type's size. Inserted text shows in a notice instead: 8px above and
/// below, a 20px label, and a 20px line per line of the text, 2px apart.
/// Capped like any step body: a longer edit scrolls inside the view.
///
/// The view cannot be left to take its content's height. Its body is a
/// `flex_1` region, which a column only as tall as its content gives no room
/// to, and the view closes up to its border.
fn text_edit_view_height(edit: &TextEdit, window: &Window, cx: &App) -> Pixels {
    let rem = window.rem_size();
    let row = rem * (f32::from(cx.theme().mono_font_size) / 16.0) * 1.6;
    let header = px(9.0)
        + window
            .text_style()
            .line_height
            .to_pixels(AbsoluteLength::Pixels(rem * 0.875), rem);
    let body: Pixels = match &edit.old {
        Some(old) => text_edit_hunks(old, &edit.new)
            .into_iter()
            .fold(px(0.0), |height, (removed, added)| {
                height + px(4.0) + row * (removed + added) as f32
            }),
        None => px(28.0) + px(22.0) * edit.new.split('\n').count() as f32,
    };
    (px(2.0) + header + body).min(px(STEP_BODY_MAX_H))
}

/// Which flavor of expanded body a step shows — reasoning text, or a tool-call
/// description. Both get the same left-border treatment; this just selects the
/// label color.
enum StyledBodyKind {
    Reasoning,
    Tool,
}

/// Wheel handler giving a nested scroll body proper containment: scroll the
/// inner box while it can move, then stop the event so the outer messages
/// area doesn't scroll too. (GPUI's built-in scroll listener never stops
/// propagation, so without this both containers scroll at once.) When the
/// inner box is at its limit — or has no overflow — the event falls through
/// and the outer area scrolls as usual.
///
/// Custom `on_scroll` listeners are registered after the element's
/// built-in scroll listener and therefore run before it in the bubble phase,
/// so this applies the scroll itself and then stops the event. Mirrors the
/// nested-scroll fallthrough behavior of gpui-component's input scroll
/// handling (pre-0.9 `InputState::on_scroll_wheel`).
///
/// `notify` is the panel's EntityId, captured at render time. Do NOT use
/// `window.current_view()` here instead: it unwraps the render-stack, which
/// is empty when a wheel event is dispatched outside a paint (e.g. during
/// window creation) — a hard panic, and an abort across the Windows FFI
/// boundary.
fn contained_scroll(
    handle: &ScrollHandle,
    notify: EntityId,
    event: &ScrollEvent,
    window: &mut Window,
    cx: &mut App,
) {
    let delta = event.delta.pixel_delta(window.line_height());
    // Match the built-in listener: with only vertical scrolling enabled, a
    // horizontal wheel delta scrolls vertically.
    let dy = if delta.y != px(0.0) { delta.y } else { delta.x };
    let old = handle.offset();
    let max = handle.max_offset();
    let new_y = (old.y + dy).clamp(-max.y, px(0.0));
    if new_y != old.y {
        handle.set_offset(point(old.x, new_y));
        cx.stop_propagation();
        cx.notify(notify);
    }
}

/// The expandable body under a step header: left vertical border + selectable
/// markdown text, for steps whose content is final (won't grow). The markdown
/// parse is debounced 200ms in a background thread by TextView, so it's smooth
/// even for large text. Capped at [`STEP_BODY_MAX_H`]; longer content scrolls
/// inside the body.
///
/// Structural constraints baked in here (each was a past bug):
///
/// - `base_id` + `index` must be unique per step. Both the scroll state and
///   TextView's parsed-content cache are keyed by ElementId — sharing ids
///   across bodies makes every expanded body render the same (last-parsed)
///   text.
/// - The TextView sits inside a natural-height wrapper div. TextView's root
///   is `size_full()`; resolved directly against this max-height container it
///   would take the *container's* height, clipping the content with zero
///   scroll range.
/// - The wheel handler provides nested-scroll containment (see
///   [`contained_scroll`]); without it wheeling over the body also scrolls
///   the outer messages area.
fn styled_body(
    base_id: &'static str,
    index: usize,
    kind: StyledBodyKind,
    text: String,
    notify: EntityId,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    let theme = crate::theme::chrome(cx);
    let color = match kind {
        StyledBodyKind::Reasoning => theme.muted_foreground,
        StyledBodyKind::Tool => theme.foreground,
    };
    // Persisted per-body scroll handle: the wheel handler scrolls the box
    // manually, and the offset survives re-renders.
    let scroll = window
        .use_keyed_state(
            ElementId::named_usize(format!("{base_id}-handle"), index),
            cx,
            |_, _| ScrollHandle::new(),
        )
        .read(cx)
        .clone();
    let wheel = scroll.clone();
    div()
        .id(ElementId::named_usize(format!("{base_id}-scroll"), index))
        .max_h(px(STEP_BODY_MAX_H))
        .overflow_y_scroll()
        .track_scroll(&scroll)
        .on_scroll(move |event, window, cx| contained_scroll(&wheel, notify, event, window, cx))
        .text_xs()
        .text_color(color)
        .border_l_1()
        .border_color(theme.border)
        .pl_2()
        .py_1()
        .child(
            div().child(
                TextView::markdown(
                    ElementId::named_usize(format!("{base_id}-text"), index),
                    text,
                )
                .selectable(true),
            ),
        )
}

/// Same visual style as [`styled_body`] but renders the text as a raw
/// `SharedString` — no markdown parsing, no `TextView`, no 200ms debounce —
/// so each token flush of the **active** (still-streaming) reasoning step
/// shows instantly. Capped at [`STEP_BODY_MAX_H`] with its own scroll;
/// `scroll` is the panel's live-reasoning handle, pinned to the bottom on
/// every flush. Plain text has intrinsic height, so the scroll range is
/// always correct (unlike TextView's `size_full()` root, which needs the
/// wrapper div used in [`styled_body`]).
fn plain_body(
    kind: StyledBodyKind,
    text: impl Into<SharedString>,
    scroll: &ScrollHandle,
    notify: EntityId,
    cx: &App,
) -> Stateful<Div> {
    let theme = crate::theme::chrome(cx);
    let color = match kind {
        StyledBodyKind::Reasoning => theme.muted_foreground,
        StyledBodyKind::Tool => theme.foreground,
    };
    let wheel = scroll.clone();
    div()
        // Only one live reasoning body exists at a time (the last step while
        // reasoning is active), so this id is unique.
        .id("live-reasoning-body")
        .max_h(px(STEP_BODY_MAX_H))
        .overflow_y_scroll()
        .track_scroll(scroll)
        .on_scroll(move |event, window, cx| contained_scroll(&wheel, notify, event, window, cx))
        .text_xs()
        .text_color(color)
        .border_l_1()
        .border_color(theme.border)
        .pl_2()
        .py_1()
        .child(text.into())
}

/// Build a clickable, hover-reveal step header with an optional body below it.
/// `icon` is an optional leading icon; `title` is the header label; `open`
/// controls the ▾/▸ arrow and whether `body` is rendered. The toggle arrow sits
/// at the end of the header and is hidden until the header is hovered.
#[allow(clippy::too_many_arguments)]
fn step_toggle<B: IntoElement>(
    id: impl Into<ElementId>,
    group: String,
    icon: Option<IconName>,
    title: impl Into<String>,
    open: bool,
    title_color: Hsla,
    trailing_child: Option<Div>,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    body: Option<B>,
    cx: &App,
) -> impl IntoElement {
    let theme = crate::theme::chrome(cx);
    let title = title.into();
    let mut header = div()
        .id(id)
        .group(group.clone())
        .flex()
        .flex_row()
        .gap_1()
        .items_center()
        .text_xs()
        .text_color(title_color)
        .cursor_pointer()
        .hover(|s| s.bg(theme.muted).rounded_md());
    if let Some(name) = icon {
        header = header.child(
            div()
                .w(px(14.0))
                .h(px(14.0))
                .flex()
                .items_center()
                .justify_center()
                // A shade lighter than the title: anchor, not competition.
                .text_color(theme.muted_foreground)
                .child(gpui_component::Icon::new(name)),
        );
    }
    header = header.child(div().child(title));
    if let Some(extra) = trailing_child {
        header = header.child(extra);
    }
    header = header.child(
        div()
            .text_xs()
            .text_color(theme.muted_foreground)
            .opacity(0.0)
            .group_hover(group.clone(), |s| s.opacity(1.0))
            .child(if open { "▾" } else { "▸" }),
    );
    // The kit's Collapsible holds the body: while closed it leaves the body
    // out entirely, and without a motion id it opens with no animation — the
    // transcript is a virtual list that measures its rows, so no height may
    // be in flight.
    // `test_support` comes last: under the driver feature it wraps the
    // element it observes.
    let header = header.aria_expanded(open).on_click(on_click);
    let region = Collapsible::new()
        .open(open)
        .gap_1()
        .w_full()
        .child(header.test_support());
    match body {
        Some(body) => region.content(body).into_any_element(),
        None => region.into_any_element(),
    }
}

/// Format a color JSON value (`0xRRGGBB` integer) as `#RRGGBB`, if present.
fn color_hex(v: Option<&serde_json::Value>) -> Option<String> {
    let n = v.and_then(|x| x.as_f64())? as u32;
    Some(format!("#{:06X}", n))
}

/// A very short inline label for a tool chip — what distinguishes this call at
/// a glance without expanding. For text it's the content (truncated); for
/// shapes it's the position; returns empty if nothing useful can be shown.
fn tool_chip_preview(name: &str, args: &serde_json::Value) -> String {
    let obj = match args.as_object() {
        Some(o) => o,
        None => return String::new(),
    };
    let f = |k: &str| obj.get(k).and_then(|v| v.as_f64());
    match name {
        "draw_text" => {
            let text = obj.get("text").and_then(|v| v.as_str()).unwrap_or("");
            let one_line: String = text.chars().filter(|c| *c != '\n').take(10).collect();
            if text.chars().count() > 10 {
                format!("「{one_line}…」")
            } else if !one_line.is_empty() {
                format!("「{one_line}」")
            } else {
                String::new()
            }
        }
        "draw_rectangle" | "draw_ellipse" | "draw_diamond" => {
            let (x, y) = (f("x"), f("y"));
            if let (Some(x), Some(y)) = (x, y) {
                format!("({x:.0},{y:.0})")
            } else {
                String::new()
            }
        }
        "draw_line" | "draw_arrow" => {
            let n = obj
                .get("points")
                .and_then(|v| v.as_array())
                .map(|a| a.len())
                .unwrap_or(0);
            if n > 0 {
                format!("{n} 点")
            } else {
                String::new()
            }
        }
        "draw_mindmap" => {
            let nodes = json_tree_nodes(obj.get("root"));
            if nodes > 0 {
                format!("{nodes} 节点")
            } else {
                String::new()
            }
        }
        _ => String::new(),
    }
}

/// Count nodes in a nested mind map tree from its raw JSON form
/// (`{"text":..., "children":[...]}`).
fn json_tree_nodes(v: Option<&serde_json::Value>) -> usize {
    let Some(v) = v else {
        return 0;
    };
    let children = v
        .get("children")
        .and_then(|c| c.as_array())
        .map(|a| a.iter().map(|c| json_tree_nodes(Some(c))).sum::<usize>())
        .unwrap_or(0);
    1 + children
}

/// Build the full expanded-body text for a tool step: the friendly parameter
/// description, plus the tool's result text (if any, e.g. "已添加到画布").
fn tool_body_text(name: &str, args: &serde_json::Value, result: &str, error: bool) -> String {
    let mut out = tool_call_detail(name, args);
    if !result.is_empty() {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(if error { "→ ✕ " } else { "→ ✓ " });
        out.push_str(result);
    }
    out
}

/// A friendly, human-readable description of one tool call: what shape it drew
/// and the key parameters (coordinates, size, points, color…). Falls back to a
/// pretty-printed JSON blob if the arguments don't match a known shape or carry
/// none of the expected fields.
fn tool_call_detail(name: &str, args: &serde_json::Value) -> String {
    let obj = match args.as_object() {
        Some(o) => o,
        None => return args.to_string(),
    };
    let f = |k: &str| obj.get(k).and_then(|v| v.as_f64());
    let out = match name {
        "draw_rectangle" | "draw_ellipse" | "draw_diamond" => {
            let kind = tool_label(name);
            let (x, y, w, h) = (f("x"), f("y"), f("w"), f("h"));
            let mut out = String::new();
            if let (Some(x), Some(y)) = (x, y) {
                out.push_str(&format!("{kind} ({x:.0}, {y:.0})"));
            }
            if let (Some(w), Some(h)) = (w, h) {
                if !out.is_empty() {
                    out.push('，');
                }
                out.push_str(&format!("宽 {w:.0} × 高 {h:.0}"));
            }
            push_style(&mut out, obj.get("style"));
            out
        }
        "draw_line" | "draw_arrow" => {
            let kind = tool_label(name);
            let n = obj
                .get("points")
                .and_then(|v| v.as_array())
                .map(|a| a.len())
                .unwrap_or(0);
            let mut out = format!("{kind}，经过 {n} 个点");
            push_style(&mut out, obj.get("style"));
            out
        }
        "draw_text" => {
            let text = obj.get("text").and_then(|v| v.as_str()).unwrap_or("");
            let mut out = format!("文本「{}」", text.replace('\n', " "));
            let (x, y) = (f("x"), f("y"));
            if let (Some(x), Some(y)) = (x, y) {
                out.push_str(&format!("，位置 ({x:.0}, {y:.0})"));
            }
            if let Some(fs) = f("font_size") {
                out.push_str(&format!("，字号 {:.0}", fs));
            }
            out
        }
        "update_element" => {
            let mut out = format!("元素 #{}", short_id(args));
            let change = update_change_preview(args);
            if !change.is_empty() {
                out.push_str(&format!("：{change}"));
            }
            out
        }
        "delete_element" => format!("元素 #{}", short_id(args)),
        "clear_canvas" => "清空画布上的所有元素".to_string(),
        "list_elements" => "查询画布上的所有元素".to_string(),
        "use_skill" => {
            let s = obj.get("name").and_then(|v| v.as_str()).unwrap_or("?");
            format!("场景技能「{s}」的构图规范（按需加载，非画布元素）")
        }
        "delete_page" => {
            let n = args
                .get("number")
                .and_then(|v| v.as_u64())
                .map(|n| format!("第 {n} 页"))
                .unwrap_or_else(|| "最后一页".to_string());
            format!("{n}（页框；页内元素保留在画布上）")
        }
        "add_page" => {
            let title = obj
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("未命名");
            let ratio = obj.get("ratio").and_then(|v| v.as_str()).unwrap_or("16:9");
            let effect = obj
                .get("effect")
                .and_then(|v| v.as_str())
                .unwrap_or("slide");
            format!("「{title}」（{ratio} · {effect}）")
        }
        _ => String::new(),
    };
    if out.trim().is_empty() {
        serde_json::to_string_pretty(args).unwrap_or_else(|_| args.to_string())
    } else {
        out
    }
}

/// Append a short style summary (stroke / fill colors) to a tool description.
fn push_style(out: &mut String, style: Option<&serde_json::Value>) {
    let style = match style.and_then(|v| v.as_object()) {
        Some(s) => s,
        None => return,
    };
    let stroke = color_hex(style.get("stroke"));
    let fill = color_hex(style.get("fill"));
    if stroke.is_some() || fill.is_some() {
        out.push('\n');
        let parts: Vec<String> = [
            stroke.map(|c| format!("描边 {c}")),
            fill.map(|c| format!("填充 {c}")),
        ]
        .into_iter()
        .flatten()
        .collect();
        out.push_str(&parts.join(" · "));
    }
}

#[cfg(test)]
mod tests {
    use super::{
        compact_bar_width, only_checked, streaming_status_text, tool_body_text, tool_call_detail,
        tool_chip_preview, tool_header, tool_op, ToolOp, COMPACT_BAR_WIDTH,
    };

    #[test]
    fn a_single_group_reports_its_checked_toggle_if_any() {
        assert_eq!(only_checked(&[false, true, false]), Some(1));
        // Clicking the toggle that was checked leaves none checked.
        assert_eq!(only_checked(&[false, false, false]), None);
    }

    #[test]
    fn the_compact_bar_stops_short_of_the_zoom_bar() {
        // The zoom bar is centered on nothing: it hugs the right edge, 336px
        // wide with its inset, however wide the window. The compact bar is
        // centered, so its right end has to stay clear of it on every span
        // down to the one where it can shrink no further (1010px: 320 of bar
        // and the floats' room either side).
        for span in [1010.0, 1187.0, 1280.0, 1369.0, 1370.0, 1440.0, 1920.0] {
            let right = span / 2.0 + compact_bar_width(span) / 2.0;
            assert!(
                right <= span - 336.0 - 8.0,
                "span {span}: the bar ends at {right}, over the zoom bar"
            );
        }
        assert_eq!(compact_bar_width(1370.0), COMPACT_BAR_WIDTH);
        assert_eq!(compact_bar_width(1920.0), COMPACT_BAR_WIDTH);
        assert_eq!(compact_bar_width(1009.0), 320.0);
    }

    #[test]
    fn use_skill_step_shows_skill_name() {
        let args: serde_json::Value = serde_json::from_str(r#"{"name":"mindmap"}"#).unwrap();
        let title = tool_header("use_skill", &args);
        assert_eq!(title, "加载技能 mindmap");
        let detail = tool_call_detail("use_skill", &args);
        assert!(detail.contains("mindmap"));
    }

    #[test]
    fn tool_detail_describes_rectangle_with_coords_and_size() {
        // Colors as decimals: 0x1e1e1e = 1973790, 0xa5d8ff = 10868991.
        let args: serde_json::Value = serde_json::from_str(
            r#"{"x":100.0,"y":200.0,"w":120.0,"h":60.0,"style":{"stroke":1973790,"fill":10868991}}"#,
        )
        .unwrap();
        let detail = tool_call_detail("draw_rectangle", &args);
        assert!(detail.contains("矩形"));
        assert!(detail.contains("(100, 200)"));
        assert!(detail.contains("宽 120 × 高 60"));
        assert!(detail.contains("描边 #1E1E1E"));
        assert!(detail.contains("填充 #A5D8FF"));
    }

    #[test]
    fn tool_detail_describes_text_content() {
        let args: serde_json::Value =
            serde_json::from_str(r#"{"x":5.0,"y":6.0,"text":"开始","font_size":24.0}"#).unwrap();
        let detail = tool_call_detail("draw_text", &args);
        assert!(detail.contains("文本「开始」"));
        assert!(detail.contains("位置 (5, 6)"));
        assert!(detail.contains("字号 24"));
    }

    #[test]
    fn tool_detail_counts_points_for_arrow() {
        let args: serde_json::Value = serde_json::from_str(
            r#"{"points":[{"x":0.0,"y":0.0},{"x":10.0,"y":0.0},{"x":10.0,"y":20.0}]}"#,
        )
        .unwrap();
        let detail = tool_call_detail("draw_arrow", &args);
        assert!(detail.contains("箭头"));
        assert!(detail.contains("3 个点"));
    }

    #[test]
    fn tool_detail_falls_back_to_json_for_unknown_args() {
        let args: serde_json::Value = serde_json::from_str(r#"{"weird":true}"#).unwrap();
        let detail = tool_call_detail("draw_rectangle", &args);
        // No recognizable shape fields → pretty JSON fallback.
        assert!(detail.contains("weird"));
    }

    #[test]
    fn chip_preview_shows_text_content_truncated() {
        let short = serde_json::from_str(r#"{"text":"开始"}"#).unwrap();
        assert_eq!(tool_chip_preview("draw_text", &short), "「开始」");
        // Long text is truncated to 10 chars with an ellipsis.
        let long = serde_json::from_str(r#"{"text":"输入用户名和密码并提交"}"#).unwrap();
        let p = tool_chip_preview("draw_text", &long);
        assert!(p.starts_with("「"));
        assert!(p.ends_with("…」"));
    }

    #[test]
    fn chip_preview_shows_shape_position() {
        let args = serde_json::from_str(r#"{"x":100.0,"y":200.0,"w":120.0,"h":60.0}"#).unwrap();
        assert_eq!(tool_chip_preview("draw_rectangle", &args), "(100,200)");
    }

    #[test]
    fn chip_preview_empty_for_unknown_or_missing() {
        let args = serde_json::from_str(r#"{"weird":true}"#).unwrap();
        assert_eq!(tool_chip_preview("draw_rectangle", &args), "");
    }

    #[test]
    fn chip_preview_shows_point_count_for_line() {
        let args = serde_json::from_str(
            r#"{"points":[{"x":0.0,"y":0.0},{"x":1.0,"y":1.0},{"x":2.0,"y":0.0}]}"#,
        )
        .unwrap();
        assert_eq!(tool_chip_preview("draw_arrow", &args), "3 点");
    }

    #[test]
    fn body_text_appends_result_when_present() {
        let args = serde_json::from_str(r#"{"x":100.0,"y":200.0,"w":120.0,"h":60.0}"#).unwrap();
        // No result -> just the detail, no arrow.
        let without = tool_body_text("draw_rectangle", &args, "", false);
        assert!(!without.contains("已添加到画布"));
        // Success result -> detail + "→ ✓ 已添加到画布".
        let with = tool_body_text("draw_rectangle", &args, "已添加到画布", false);
        assert!(with.contains("矩形"));
        assert!(with.contains("→ ✓ 已添加到画布"));
        // Error result is marked with ✕.
        let err = tool_body_text("update_element", &args, "找不到元素 id=abc", true);
        assert!(err.contains("→ ✕ 找不到元素 id=abc"));
    }

    #[test]
    fn tool_header_distinguishes_add_update_delete_query() {
        // Add: "新增矩形 (100,200)"
        let title = tool_header(
            "draw_rectangle",
            &serde_json::from_str(r#"{"x":100.0,"y":200.0,"w":10.0,"h":20.0}"#).unwrap(),
        );
        assert_eq!(title, "新增矩形 (100,200)");

        // Update carries the id + what changed (position, no arrow).
        let title = tool_header(
            "update_element",
            &serde_json::from_str(r#"{"id":"abc12345-aaaa-bbbb","x":5.0,"y":6.0}"#).unwrap(),
        );
        assert_eq!(title, "修改 #abc12345 位置 (5,6)");

        // Update of text only.
        let title = tool_header(
            "update_element",
            &serde_json::from_str(r#"{"id":"abc12345","text":"开始"}"#).unwrap(),
        );
        assert_eq!(title, "修改 #abc12345 文字「开始」");

        // Delete carries the id.
        let title = tool_header(
            "delete_element",
            &serde_json::from_str(r#"{"id":"abc12345-aaaa-bbbb"}"#).unwrap(),
        );
        assert_eq!(title, "删除 #abc12345");

        // Query needs no args.
        let title = tool_header("list_elements", &serde_json::Value::Null);
        assert_eq!(title, "查询元素");

        // Clear canvas.
        let title = tool_header("clear_canvas", &serde_json::Value::Null);
        assert_eq!(title, "清空画布");
        assert_eq!(tool_op("clear_canvas"), ToolOp::Clear);
    }

    #[test]
    fn compact_status_shows_latest_reasoning_even_after_text() {
        use super::super::client::AssistantStep;
        // 画图场景：模型先叙述（text 已进 buffer），再开始新一轮思考。
        // 旧实现 buffer 优先，之后的思考全部被遮蔽——本测试锁定修复。
        let steps = vec![
            AssistantStep::Text {
                text: "马上开画…".into(),
            },
            AssistantStep::Reasoning {
                text: "先画一个圆角矩形作为标题底".into(),
            },
        ];
        assert_eq!(
            streaming_status_text(&steps, "马上开画…"),
            "先画一个圆角矩形作为标题底"
        );
    }

    #[test]
    fn compact_status_follows_step_sequence() {
        use super::super::client::AssistantStep;
        // 空 → 正在思考
        assert_eq!(streaming_status_text(&[], ""), "正在思考…");
        // buffer 已有字但 step 尚未 flush → 显示 buffer 尾
        assert_eq!(streaming_status_text(&[], "hello"), "hello");
        // 空思考步 → 思考中
        assert_eq!(
            streaming_status_text(&[AssistantStep::Reasoning { text: "".into() }], ""),
            "思考中…"
        );
        // 工具步 → 工具名
        assert!(streaming_status_text(
            &[
                AssistantStep::Reasoning { text: "想".into() },
                AssistantStep::Tool {
                    name: "draw_rectangle".into(),
                    args: serde_json::Value::Null,
                    done: false,
                    error: false,
                    id: "1".into(),
                    result: String::new(),
                    text_edit: None,
                }
            ],
            ""
        )
        .starts_with("正在调用工具"));
        // 文本步 → 文本尾
        assert_eq!(
            streaming_status_text(
                &[AssistantStep::Text {
                    text: "done".into()
                }],
                "done"
            ),
            "done"
        );
    }
}
