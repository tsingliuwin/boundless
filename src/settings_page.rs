//! App-wide settings page: an independent full-area overlay built on the
//! gpui-kit `Settings` component (sidebar + search + grouped items).
//! All settings the app accumulates are consolidated here — the AI chat
//! panel no longer hosts its own settings section.
//!
//! The page is owned by `BoardView` (created eagerly, shown via
//! `settings_open`), rendered above all other chrome inside the board's
//! content area, below the Windows menu bar. Saving pushes the new
//! `AiSettings` into the live AI panel through `BoardView::on_settings_saved`.

use gpui::prelude::*;
use gpui::*;
use gpui_component::alert::Alert;
use gpui_component::button::{Button, ButtonVariants, Toggle, ToggleGroup, ToggleVariants};
use gpui_component::input::{Input, InputState};
use gpui_component::setting::{
    RenderOptions, SettingField, SettingGroup, SettingItem, SettingPage as KitSettingPage, Settings,
};
use gpui_component::{h_flex, v_flex, AxisExt, Disableable, Icon, IconName, Sizable};

use crate::ai::settings::AiSettings;
use crate::board::BoardView;

/// The settings page entity. Lives for the whole session so the input states
/// (and their IME state) survive open/close cycles; fields are re-synced from
/// disk on every open.
pub struct SettingsPage {
    board: WeakEntity<BoardView>,
    /// AI 模型 fields, single-line.
    base_url_input: Entity<InputState>,
    api_key_input: Entity<InputState>,
    model_input: Entity<InputState>,
    /// The workspace root, shown in an input the reader cannot type in, so
    /// that it looks like the path it is. Filled in by `render`.
    workspace_input: Entity<InputState>,
    /// (is_error, text) message shown next to the save button.
    notice: Option<(bool, String)>,
}

impl SettingsPage {
    pub fn new(board: WeakEntity<BoardView>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let settings = AiSettings::load();
        let base_url_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("https://api.openai.com/v1")
                .default_value(settings.base_url.clone())
        });
        let api_key_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("sk-...")
                .masked(true)
                .default_value(settings.api_key.clone())
        });
        let model_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("gpt-4o-mini")
                .default_value(settings.model.clone())
        });
        // The page is made while the board is still being made, so the board
        // cannot be read here: the input starts empty, and `render` — the
        // first one included — brings it to the workspace in use.
        let workspace_input = cx.new(|cx| InputState::new(window, cx));
        Self {
            board,
            base_url_input,
            api_key_input,
            model_input,
            workspace_input,
            notice: None,
        }
    }

    /// The workspace root as text, or nothing if the board is gone.
    fn root_text(&self, cx: &App) -> String {
        self.board
            .upgrade()
            .map(|b| b.read(cx).workspace_root().display().to_string())
            .unwrap_or_default()
    }

    /// Re-sync the fields from disk. Called on every open so a reopened page
    /// shows the last *saved* values, not leftover unsaved edits.
    pub fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let settings = AiSettings::load();
        self.base_url_input.update(cx, |s, cx| {
            s.set_value(settings.base_url.clone(), window, cx)
        });
        self.api_key_input.update(cx, |s, cx| {
            s.set_value(settings.api_key.clone(), window, cx)
        });
        self.model_input
            .update(cx, |s, cx| s.set_value(settings.model.clone(), window, cx));
        self.notice = None;
        cx.notify();
    }

    /// Persist the fields to disk and push the new settings into the live AI
    /// panel. Blank fields fall back to the defaults (the rule the old
    /// in-panel settings used); `reasoning_effort` is preserved from disk —
    /// the panel's toolbar toggle owns it.
    fn save(&mut self, cx: &mut Context<Self>) {
        let base_url = self.base_url_input.read(cx).value().to_string();
        let api_key = self.api_key_input.read(cx).value().to_string();
        let model = self.model_input.read(cx).value().to_string();
        let mut settings = AiSettings::load();
        settings.base_url = if base_url.trim().is_empty() {
            AiSettings::default().base_url
        } else {
            base_url.trim().to_string()
        };
        settings.api_key = api_key.trim().to_string();
        settings.model = if model.trim().is_empty() {
            AiSettings::default().model
        } else {
            model.trim().to_string()
        };
        match settings.save() {
            Ok(()) => {
                self.notice = Some((false, "设置已保存".to_string()));
                if let Some(board) = self.board.upgrade() {
                    board.update(cx, |board, cx| board.on_settings_saved(cx));
                }
            }
            Err(e) => self.notice = Some((true, format!("保存失败: {e}"))),
        }
        cx.notify();
    }
}

impl Render for SettingsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = crate::theme::chrome(cx);

        // The workspace can change while the page is open — its own buttons
        // change it — so the path is kept to the board's, not read once.
        let root = self.root_text(cx);
        if self.workspace_input.read(cx).value().to_string() != root {
            self.workspace_input
                .update(cx, |s, cx| s.set_value(root, window, cx));
        }

        // Header: page title + close (X) button. The menu bar's gear button
        // toggles the page; X (and Esc outside an input) closes it.
        let header = h_flex()
            .items_center()
            .justify_between()
            .h(px(48.0))
            .px_4()
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .text_base()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("设置"),
            )
            .child(
                Button::new("settings-close")
                    .ghost()
                    .small()
                    .icon(Icon::new(IconName::Close))
                    .tooltip("关闭设置")
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(board) = this.board.upgrade() {
                            board.update(cx, |board, cx| board.close_settings(cx));
                        }
                    })),
            );

        // ---- AI 模型 page ----
        let ai_group = SettingGroup::new()
            .item(text_item(
                "ai-base-url",
                "Base URL",
                "OpenAI 兼容接口的地址，留空用默认值。",
                &self.base_url_input,
                ["Base URL", "接口地址"],
            ))
            .item(text_item(
                "ai-api-key",
                "API Key",
                "调用接口的密钥，只保存在这台电脑上。",
                &self.api_key_input,
                ["API Key", "密钥"],
            ))
            .item(text_item(
                "ai-model",
                "模型",
                "接口提供的模型名称，留空用默认值。",
                &self.model_input,
                ["模型", "model"],
            ))
            .item(save_item(&self.notice, cx));

        let ai_page = KitSettingPage::new("AI 模型")
            .icon(IconName::Bot)
            .description("配置 OpenAI 兼容接口，AI无界通过它调用模型、在画布上直接创作。")
            .default_open(true)
            .group(ai_group);

        // ---- 工作区 page ----
        let workspace_input = self.workspace_input.clone();
        let weak_ws = cx.weak_entity();

        let ws_group = SettingGroup::new().item(
            SettingItem::new(
                "工作区目录",
                SettingField::render(move |options, _, _| {
                    let weak_ws = weak_ws.clone();
                    v_flex()
                        .w_full()
                        .gap_3()
                        .child(
                            Input::new(&workspace_input)
                                .aria_label("当前工作区")
                                .disabled(true)
                                .with_size(options.size()),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                // Primary: pick any directory as the workspace.
                                .child(
                                    Button::new("workspace-pick")
                                        .label("更改目录…")
                                        .disabled(options.is_disabled())
                                        .on_click({
                                            let weak_pick = weak_ws.clone();
                                            move |_, _, cx: &mut App| {
                                            // ⚠️ The modal folder picker must run outside
                                            // any entity borrow: its message loop pumps
                                            // GPUI tasks (e.g. the board's autosave
                                            // ticker) that need the App borrow —
                                            // borrowing re-entrantly panics the process.
                                            let weak_pick = weak_pick.clone();
                                            cx.spawn(async move |cx| {
                                                if let Some(dir) = rfd::FileDialog::new()
                                                    .set_title("选择工作区目录")
                                                    .pick_folder()
                                                {
                                                    weak_pick
                                                        .update(
                                                            cx,
                                                            |this: &mut SettingsPage, cx| {
                                                                if let Some(board) = this.board.upgrade() {
                                                                    board.update(cx, |board, cx| {
                                                                        board.switch_workspace(dir, cx)
                                                                    });
                                                                }
                                                            },
                                                        )
                                                        .ok();
                                                }
                                            })
                                            .detach();
                                            }
                                        }),
                                )
                                // Secondary: back to ~/.boundless/workspace.
                                .child(
                                    Button::new("workspace-default")
                                        .outline()
                                        .label("恢复默认位置")
                                        .disabled(options.is_disabled())
                                        .on_click(move |_, _, cx: &mut App| {
                                            weak_ws
                                                .update(cx, |this: &mut SettingsPage, cx| {
                                                    if let Some(board) = this.board.upgrade() {
                                                        board.update(cx, |board, cx| {
                                                            board.switch_workspace(
                                                                crate::workspace::Workspace::default_root(),
                                                                cx,
                                                            )
                                                        });
                                                    }
                                                })
                                                .ok();
                                        }),
                                ),
                        )
                }),
            )
            .id("workspace-item")
            // A path is as long as it is, and the buttons go under it.
            .layout(Axis::Vertical)
            .description(
                "白板文件保存在工作区目录下，对话记录等数据存放于 工作区/.boundless/。切换目录后即在新工作区中创作。",
            )
            .keywords(["工作区", "目录", "workspace"]),
        );

        let ws_page = KitSettingPage::new("工作区")
            .icon(IconName::FolderOpen)
            .description("白板和对话记录存放的位置。")
            .group(ws_group);

        // ---- 外观 page: light / dark / system theme pick. ----
        let weak_theme = cx.weak_entity();
        let theme_page = KitSettingPage::new("外观")
            .icon(IconName::Sun)
            .description("应用界面配色：浅色纸白 / 深色墨黑 / 跟随系统。")
            .group(
                SettingGroup::new().item(
                    SettingItem::new(
                        "配色",
                        SettingField::render(move |_, _, cx| {
                            weak_theme
                                .update(cx, |this, cx| this.theme_mode_group(cx))
                                .unwrap_or_else(|_| ToggleGroup::new("theme-mode"))
                        }),
                    )
                    .id("theme-item")
                    .description("浅色纸白、深色墨黑，或跟随系统本身的深浅设置。")
                    .keywords(["主题", "外观", "深色", "dark", "theme"]),
                ),
            );

        let settings = Settings::new("app-settings").pages([theme_page, ai_page, ws_page]);

        div()
            .id("settings-page")
            .absolute()
            .inset_0()
            .flex()
            .flex_col()
            .bg(theme.popover)
            .child(header)
            .child(div().flex_1().min_h_0().child(settings))
    }
}

impl SettingsPage {
    /// 浅色 / 深色 / 跟随系统 as the kit's segmented group, on the theme in
    /// use.
    fn theme_mode_group(&self, cx: &mut Context<Self>) -> ToggleGroup {
        let weak = cx.weak_entity();
        // A group takes the click itself: an item's own handler is never
        // called. It reports what each item is checked as after the click —
        // the one picked, on. Activating the item that is already on turns
        // it off and no other on, which is no pick at all.
        let mut group = ToggleGroup::new("theme-mode")
            .single()
            .segmented()
            .outline()
            .accessibility_label("配色")
            .on_click(move |next, _, cx: &mut App| {
                if let Some(pref) = next.iter().position(|on| *on).map(|ix| THEME_PREFS[ix]) {
                    crate::theme::set_pref(pref, cx);
                    // The theme is applied; the row is redrawn to show which
                    // one is on.
                    weak.update(cx, |_, cx| cx.notify()).ok();
                }
            });
        let current = crate::theme::current_pref();
        for (ix, pref) in THEME_PREFS.iter().enumerate() {
            group = group.child(
                Toggle::new(ElementId::named_usize("theme-mode", ix))
                    .label(pref.label())
                    .checked(*pref == current),
            );
        }
        group
    }
}

/// The theme modes, in the order the 外观 page lists them.
const THEME_PREFS: [crate::theme::ThemePref; 3] = [
    crate::theme::ThemePref::Light,
    crate::theme::ThemePref::Dark,
    crate::theme::ThemePref::System,
];

/// One text field of the AI 模型 page, in the kit's standard row: the title
/// and what the field is for on the left, the input on the right. The input
/// belongs to an `InputState` that lives as long as the page does, so a
/// composition in progress survives the page being closed.
fn text_item(
    id: &'static str,
    title: &'static str,
    description: &'static str,
    state: &Entity<InputState>,
    keywords: [&'static str; 2],
) -> SettingItem {
    let state = state.clone();
    SettingItem::new(
        title,
        SettingField::render(move |options, _, _| text_input(&state, title, options)),
    )
    .id(id)
    .description(description)
    .keywords(keywords)
}

/// A field's input, sized as the kit sizes its own text fields: a fixed
/// width beside its title, the whole row under it.
fn text_input(
    state: &Entity<InputState>,
    title: &str,
    options: &RenderOptions,
) -> impl IntoElement {
    Input::new(state)
        .aria_label(title.to_string())
        .disabled(options.is_disabled())
        .with_size(options.size())
        .map(|this| {
            if options.layout().is_horizontal() {
                this.w_64()
            } else {
                this.w_full()
            }
        })
}

/// The row that saves the AI 模型 page, with what came of the last save.
fn save_item(notice: &Option<(bool, String)>, cx: &mut Context<SettingsPage>) -> SettingItem {
    let weak_save = cx.weak_entity();
    let notice = notice.clone();
    SettingItem::render(move |_, _, _| {
        // What came of the last save, as the kit's alert: green when it
        // went through, red when it did not.
        let notice: AnyElement = match &notice {
            Some((true, text)) => Alert::error("settings-notice", text.clone())
                .small()
                .into_any_element(),
            Some((false, text)) => Alert::success("settings-notice", text.clone())
                .small()
                .into_any_element(),
            None => div().into_any_element(),
        };
        h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .gap_2()
            .child(notice)
            .child(Button::new("settings-save").label("保存").on_click({
                let weak_save = weak_save.clone();
                move |_, _, cx: &mut App| {
                    weak_save.update(cx, |this, cx| this.save(cx)).ok();
                }
            }))
    })
    .keywords(["保存", "save"])
}
