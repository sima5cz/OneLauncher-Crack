use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use freya::prelude::*;
use freya::text_edit::Clipboard;

use crate::components::{
    Button, Dropdown, Icon, IconType, ScrollArea, TextInput, centered_spinner, open_folder_button,
    toggle_controlled, validate_number,
};
use crate::i18n::{t, tf};
use crate::server::{self, ServerConfig, ServerSnapshot};
use crate::theme::{self, colors, rounded, text_size};
use crate::ui::border_all_color;

const DIFFICULTIES: [&str; 4] = ["peaceful", "easy", "normal", "hard"];
const GAMEMODES: [&str; 4] = ["survival", "creative", "adventure", "spectator"];

#[derive(PartialEq)]
pub struct Server;

impl Component for Server {
    fn render(&self) -> impl IntoElement {
        let mut snapshot = use_state(|| None::<ServerSnapshot>);
        let mut versions = use_state(Vec::<String>::new);
        let alive = use_hook(|| Rc::new(Cell::new(true)));
        let alive_poll = alive.clone();
        let alive_versions = alive.clone();
        let alive_drop = alive;
        use_drop(move || alive_drop.set(false));
        use_hook(move || {
            spawn(async move {
                loop {
                    if !alive_poll.get() {
                        break;
                    }
                    let snap = server::snapshot().await;
                    snapshot.set_if_modified(Some(snap));
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
            });
            spawn(async move {
                loop {
                    if !alive_versions.get() {
                        break;
                    }
                    if let Ok(list) = server::available_versions().await
                        && !list.is_empty()
                    {
                        versions.set_if_modified(list);
                        break;
                    }
                    tokio::time::sleep(Duration::from_secs(30)).await;
                }
            });
            spawn(async move {
                let _ = server::refresh_network().await;
            });
        });

        let current = snapshot.read().clone();
        let loaded_versions = versions.read().clone();
        match current {
            Some(snapshot) => ServerPage {
                snapshot,
                versions: loaded_versions,
            }
            .into_element(),
            None => rect()
                .width(Size::fill())
                .height(Size::fill())
                .child(centered_spinner(t("oneclient.server.loading")))
                .into_element(),
        }
    }
}

#[derive(Clone, Copy)]
struct Draft {
    version: State<String>,
    port: State<String>,
    memory: State<String>,
    max_players: State<String>,
    motd: State<String>,
    difficulty: State<String>,
    gamemode: State<String>,
    online_mode: State<bool>,
    pvp: State<bool>,
    white_list: State<bool>,
    eula: State<bool>,
}

impl Draft {
    fn build(&self) -> Result<ServerConfig, String> {
        let version = self.version.read().trim().to_string();
        if version.is_empty() {
            return Err(t("oneclient.server.error.version").to_string());
        }

        let port: u16 = self
            .port
            .read()
            .trim()
            .parse()
            .map_err(|_| t("oneclient.server.error.port").to_string())?;
        if port == 0 {
            return Err(t("oneclient.server.error.port").to_string());
        }

        let memory_mb: u32 = self
            .memory
            .read()
            .trim()
            .parse()
            .map_err(|_| t("oneclient.server.error.memory").to_string())?;
        if memory_mb < 512 {
            return Err(t("oneclient.server.error.memory").to_string());
        }

        let max_players: u32 = self
            .max_players
            .read()
            .trim()
            .parse()
            .map_err(|_| t("oneclient.server.error.max_players").to_string())?;
        if !(1..=1000).contains(&max_players) {
            return Err(t("oneclient.server.error.max_players").to_string());
        }

        Ok(ServerConfig {
            version,
            port,
            online_mode: *self.online_mode.read(),
            motd: self.motd.read().clone(),
            max_players,
            memory_mb,
            difficulty: self.difficulty.read().clone(),
            gamemode: self.gamemode.read().clone(),
            pvp: *self.pvp.read(),
            white_list: *self.white_list.read(),
            eula: *self.eula.read(),
            jar_version: None,
        })
    }
}

async fn save_config(draft: Draft) -> Result<(), String> {
    let config = draft.build()?;
    server::update_config(config).await.map(|_| ())
}

async fn start_server(draft: Draft) -> Result<(), String> {
    let config = draft.build()?;
    server::update_config(config).await?;
    server::start().await
}

fn apply_result(
    result: Result<(), String>,
    ok_key: &'static str,
    mut notice: State<Option<(bool, String)>>,
) {
    match result {
        Ok(()) => notice.set(Some((true, t(ok_key).to_string()))),
        Err(err) => notice.set(Some((false, err))),
    }
}

fn card() -> Rect {
    rect()
        .vertical()
        .width(Size::fill())
        .padding(Gaps::new_all(18.))
        .spacing(12.)
        .corner_radius(rounded(14.))
        .background(colors::page_elevated())
        .border(border_all_color(1., colors::component_border()))
}

fn card_title(text: &'static str) -> impl IntoElement {
    label()
        .text(text)
        .font_size(text_size(18.))
        .font_weight(FontWeight::BOLD)
        .color(colors::fg_primary())
}

fn banner(message: String, color: Color) -> Element {
    rect()
        .horizontal()
        .width(Size::fill())
        .padding(Gaps::new_symmetric(10., 12.))
        .corner_radius(rounded(10.))
        .background(color.with_a(28))
        .child(
            label()
                .text(message)
                .width(Size::fill())
                .font_size(text_size(12.))
                .color(colors::fg_primary()),
        )
        .into_element()
}

fn field_column(label_text: &str, hint: &str, control: impl IntoElement) -> Element {
    let mut column = rect()
        .vertical()
        .width(Size::flex(1.0))
        .spacing(5.)
        .child(
            label()
                .text(label_text.to_string())
                .width(Size::fill())
                .font_size(text_size(13.))
                .font_weight(FontWeight::MEDIUM)
                .color(colors::fg_primary()),
        )
        .child(control);
    if !hint.is_empty() {
        column = column.child(
            label()
                .text(hint.to_string())
                .width(Size::fill())
                .font_size(text_size(11.))
                .color(colors::fg_secondary()),
        );
    }
    column.into_element()
}

fn toggle_field(title: &str, description: &str, control: impl IntoElement) -> Element {
    rect()
        .horizontal()
        .width(Size::flex(1.0))
        .content(Content::Flex)
        .spacing(12.)
        .cross_align(Alignment::Center)
        .child(
            rect()
                .vertical()
                .width(Size::flex(1.0))
                .spacing(2.)
                .child(
                    label()
                        .text(title.to_string())
                        .width(Size::fill())
                        .font_size(text_size(13.))
                        .font_weight(FontWeight::MEDIUM)
                        .color(colors::fg_primary()),
                )
                .child(
                    label()
                        .text(description.to_string())
                        .width(Size::fill())
                        .font_size(text_size(11.))
                        .color(colors::fg_secondary()),
                ),
        )
        .child(control)
        .into_element()
}

fn address_block(
    title: &'static str,
    address: Option<String>,
    hint: &'static str,
    copied: State<String>,
) -> Element {
    let mut block = rect()
        .vertical()
        .width(Size::flex(1.0))
        .spacing(4.)
        .child(
            label()
                .text(t(title))
                .font_size(text_size(12.))
                .font_weight(FontWeight::MEDIUM)
                .color(colors::fg_secondary()),
        );

    match address {
        Some(address) => {
            let is_copied = *copied.read() == address;
            let mut copied = copied;
            let to_copy = address.clone();
            block = block.child(
                rect()
                    .horizontal()
                    .width(Size::fill())
                    .content(Content::Flex)
                    .cross_align(Alignment::Center)
                    .spacing(8.)
                    .child(
                        rect()
                            .horizontal()
                            .width(Size::flex(1.0))
                            .padding(Gaps::new_symmetric(8., 10.))
                            .corner_radius(rounded(8.))
                            .background(colors::component_bg())
                            .border(border_all_color(1., colors::component_border()))
                            .child(
                                label()
                                    .text(address)
                                    .width(Size::fill())
                                    .font_family(theme::mono_font())
                                    .font_size(text_size(13.))
                                    .color(colors::fg_primary()),
                            ),
                    )
                    .child(
                        Button::new()
                            .secondary()
                            .small()
                            .on_press(move |_| {
                                if Clipboard::set(to_copy.clone()).is_ok() {
                                    copied.set(to_copy.clone());
                                }
                            })
                            .child(Icon::new(IconType::Copy01).size(13.))
                            .text(if is_copied {
                                t("oneclient.server.action.copied")
                            } else {
                                t("oneclient.server.action.copy")
                            }),
                    ),
            );
        }
        None => {
            block = block.child(
                rect()
                    .horizontal()
                    .width(Size::fill())
                    .padding(Gaps::new_symmetric(8., 10.))
                    .corner_radius(rounded(8.))
                    .background(colors::component_bg())
                    .border(border_all_color(1., colors::component_border()))
                    .child(
                        label()
                            .text(t("oneclient.server.share.public_unknown"))
                            .font_size(text_size(13.))
                            .color(colors::fg_secondary()),
                    ),
            );
        }
    }

    block
        .child(
            label()
                .text(t(hint))
                .font_size(text_size(11.))
                .color(colors::fg_secondary()),
        )
        .into_element()
}

fn status_info(snapshot: &ServerSnapshot) -> (&'static str, Color) {
    if snapshot.starting {
        (t("oneclient.server.status.starting"), colors::code_warn())
    } else if snapshot.stopping {
        (t("oneclient.server.status.stopping"), colors::code_warn())
    } else if snapshot.running && snapshot.ready {
        (t("oneclient.server.status.ready"), colors::success())
    } else if snapshot.running {
        (t("oneclient.server.status.running"), colors::code_warn())
    } else {
        (t("oneclient.server.status.stopped"), colors::fg_secondary())
    }
}

fn difficulty_key(value: &str) -> &'static str {
    match value {
        "peaceful" => "peaceful",
        "easy" => "easy",
        "hard" => "hard",
        _ => "normal",
    }
}

fn difficulty_label(key: &str) -> &'static str {
    match key {
        "peaceful" => t("oneclient.server.difficulty.peaceful"),
        "easy" => t("oneclient.server.difficulty.easy"),
        "hard" => t("oneclient.server.difficulty.hard"),
        _ => t("oneclient.server.difficulty.normal"),
    }
}

fn gamemode_key(value: &str) -> &'static str {
    match value {
        "creative" => "creative",
        "adventure" => "adventure",
        "spectator" => "spectator",
        _ => "survival",
    }
}

fn gamemode_label(key: &str) -> &'static str {
    match key {
        "creative" => t("oneclient.server.gamemode.creative"),
        "adventure" => t("oneclient.server.gamemode.adventure"),
        "spectator" => t("oneclient.server.gamemode.spectator"),
        _ => t("oneclient.server.gamemode.survival"),
    }
}

fn log_color(line: &str) -> Color {
    if line.starts_with("[OneClient]") {
        colors::brand()
    } else if line.contains("/ERROR") || line.contains("/FATAL") || line.contains("Exception") {
        colors::code_error()
    } else if line.contains("/WARN") {
        colors::code_warn()
    } else {
        colors::fg_secondary()
    }
}

fn send_console_line(
    raw: String,
    mut command: State<String>,
    mut notice: State<Option<(bool, String)>>,
) {
    let line = raw.trim().to_string();
    if line.is_empty() {
        return;
    }
    command.set(String::new());
    spawn(async move {
        if let Err(err) = server::send_command(line).await {
            notice.set(Some((false, err)));
        }
    });
}

#[derive(PartialEq)]
struct ServerPage {
    snapshot: ServerSnapshot,
    versions: Vec<String>,
}

impl Component for ServerPage {
    fn render(&self) -> impl IntoElement {
        let initial = &self.snapshot.config;

        let mut version = use_state({
            let value = initial.version.clone();
            move || value
        });
        let port = use_state({
            let value = initial.port.to_string();
            move || value
        });
        let memory = use_state({
            let value = initial.memory_mb.to_string();
            move || value
        });
        let max_players = use_state({
            let value = initial.max_players.to_string();
            move || value
        });
        let motd = use_state({
            let value = initial.motd.clone();
            move || value
        });
        let mut difficulty = use_state({
            let value = difficulty_key(&initial.difficulty).to_string();
            move || value
        });
        let mut gamemode = use_state({
            let value = gamemode_key(&initial.gamemode).to_string();
            move || value
        });
        let mut online_mode = use_state({
            let value = initial.online_mode;
            move || value
        });
        let mut pvp = use_state({
            let value = initial.pvp;
            move || value
        });
        let mut white_list = use_state({
            let value = initial.white_list;
            move || value
        });
        let mut eula = use_state({
            let value = initial.eula;
            move || value
        });
        let mut busy = use_state(|| false);
        let mut notice = use_state(|| None::<(bool, String)>);
        let command = use_state(String::new);
        let copied = use_state(String::new);

        let draft = Draft {
            version,
            port,
            memory,
            max_players,
            motd,
            difficulty,
            gamemode,
            online_mode,
            pvp,
            white_list,
            eula,
        };

        let snapshot = &self.snapshot;
        let running = snapshot.running;
        let starting = snapshot.starting;
        let stopping = snapshot.stopping;
        let busy_now = *busy.read();
        let eula_accepted = *eula.read();
        let online_mode_on = *online_mode.read();
        let port_value = snapshot.config.port;
        let local_address = snapshot
            .local_ip
            .as_ref()
            .map(|ip| format!("{ip}:{port_value}"));
        let public_address = snapshot
            .public_ip
            .as_ref()
            .map(|ip| format!("{ip}:{port_value}"));
        let public_error = snapshot.public_ip_error.clone();

        // ---------------------------------------------------------------- header
        let header = rect()
            .vertical()
            .spacing(4.)
            .child(
                label()
                    .text(t("oneclient.server.title"))
                    .font_size(text_size(32.))
                    .font_weight(FontWeight::BOLD)
                    .color(colors::fg_primary()),
            )
            .child(
                label()
                    .text(t("oneclient.server.description"))
                    .font_size(text_size(13.))
                    .color(colors::fg_secondary()),
            );

        // --------------------------------------------------------- status/controls
        let (status_text, status_color) = status_info(snapshot);
        let status_pill = rect()
            .horizontal()
            .cross_align(Alignment::Center)
            .spacing(8.)
            .padding(Gaps::new_symmetric(6., 12.))
            .corner_radius(rounded(999.))
            .background(status_color.with_a(28))
            .child(
                rect()
                    .width(Size::px(8.))
                    .height(Size::px(8.))
                    .corner_radius(rounded(4.))
                    .background(status_color),
            )
            .child(
                label()
                    .text(status_text)
                    .font_size(text_size(13.))
                    .font_weight(FontWeight::MEDIUM)
                    .color(status_color),
            );

        let download_text = snapshot.download.as_ref().map(|progress| {
            tf(
                "oneclient.server.download.progress",
                &[
                    &progress.version,
                    &format!("{:.0}", progress.percent),
                    &format!("{:.1}", progress.downloaded as f64 / 1_048_576.0),
                ],
            )
        });

        let error_banner = snapshot
            .error
            .clone()
            .map(|err| banner(err, colors::danger()));
        let notice_banner = notice
            .read()
            .clone()
            .map(|(ok, message)| banner(message, if ok { colors::success() } else { colors::danger() }));

        let control_card = card()
            .child(
                rect()
                    .horizontal()
                    .width(Size::fill())
                    .cross_align(Alignment::Center)
                    .spacing(12.)
                    .child(status_pill)
                    .maybe_child(download_text.map(|text| {
                        label()
                            .text(text)
                            .font_size(text_size(12.))
                            .color(colors::fg_secondary())
                            .into_element()
                    })),
            )
            .maybe_child(error_banner)
            .maybe_child(notice_banner)
            .maybe_child((!eula_accepted).then(|| {
                banner(
                    t("oneclient.server.config.eula_required").to_string(),
                    colors::code_warn(),
                )
            }))
            .child(
                rect()
                    .horizontal()
                    .width(Size::fill())
                    .content(Content::wrap_spacing(8.))
                    .spacing(8.)
                    .child(
                        Button::new()
                            .primary()
                            .enabled(!running && !starting && !busy_now && eula_accepted)
                            .on_press(move |_| {
                                if *busy.peek() {
                                    return;
                                }
                                busy.set(true);
                                notice.set(None);
                                spawn(async move {
                                    let result = start_server(draft).await;
                                    apply_result(result, "oneclient.server.notice.started", notice);
                                    busy.set(false);
                                });
                            })
                            .child(Icon::new(IconType::Play).size(14.))
                            .text(t("oneclient.server.action.start")),
                    )
                    .child(
                        Button::new()
                            .secondary()
                            .enabled(running && !stopping && !busy_now)
                            .on_press(move |_| {
                                if *busy.peek() {
                                    return;
                                }
                                busy.set(true);
                                notice.set(None);
                                spawn(async move {
                                    let result = server::stop().await;
                                    apply_result(result, "oneclient.server.notice.stopping", notice);
                                    busy.set(false);
                                });
                            })
                            .child(Icon::new(IconType::Square).size(13.))
                            .text(t("oneclient.server.action.stop")),
                    )
                    .child(
                        Button::new()
                            .danger()
                            .enabled(running && !busy_now)
                            .on_press(move |_| {
                                if *busy.peek() {
                                    return;
                                }
                                busy.set(true);
                                notice.set(None);
                                spawn(async move {
                                    let result = server::kill().await;
                                    apply_result(result, "oneclient.server.notice.killed", notice);
                                    busy.set(false);
                                });
                            })
                            .child(Icon::new(IconType::XClose).size(13.))
                            .text(t("oneclient.server.action.kill")),
                    ),
            );

        // ---------------------------------------------------------------- sharing
        let share_card = card()
            .child(
                rect()
                    .horizontal()
                    .width(Size::fill())
                    .main_align(Alignment::SpaceBetween)
                    .cross_align(Alignment::Center)
                    .spacing(12.)
                    .child(card_title(t("oneclient.server.share.title")))
                    .child(
                        Button::new()
                            .secondary()
                            .small()
                            .enabled(!busy_now)
                            .on_press(move |_| {
                                if *busy.peek() {
                                    return;
                                }
                                busy.set(true);
                                notice.set(None);
                                spawn(async move {
                                    let result = server::refresh_network().await;
                                    apply_result(result, "oneclient.server.notice.refreshed", notice);
                                    busy.set(false);
                                });
                            })
                            .child(Icon::new(IconType::RefreshCw01).size(14.))
                            .text(t("oneclient.server.action.refresh_ip")),
                    ),
            )
            .child(
                label()
                    .text(tf("oneclient.server.share.description", &[&port_value]))
                    .font_size(text_size(12.))
                    .color(colors::fg_secondary()),
            )
            .child(
                rect()
                    .horizontal()
                    .width(Size::fill())
                    .content(Content::Flex)
                    .spacing(16.)
                    .cross_align(Alignment::Start)
                    .child(address_block(
                        "oneclient.server.share.local",
                        local_address,
                        t("oneclient.server.share.local_hint"),
                        copied,
                    ))
                    .child(address_block(
                        "oneclient.server.share.public",
                        public_address,
                        t("oneclient.server.share.public_hint"),
                        copied,
                    )),
            )
            .child(if online_mode_on {
                banner(
                    t("oneclient.server.share.online_mode_warning").to_string(),
                    colors::code_warn(),
                )
            } else {
                banner(
                    t("oneclient.server.share.offline_ok").to_string(),
                    colors::success(),
                )
            })
            .maybe_child(public_error.map(|err| {
                banner(
                    tf("oneclient.server.share.public_error", &[&err]),
                    colors::code_warn(),
                )
            }))
            .child(
                label()
                    .text(tf("oneclient.server.note.forward", &[&port_value]))
                    .font_size(text_size(12.))
                    .color(colors::fg_secondary()),
            );

        // ---------------------------------------------------------------- players
        let players = &snapshot.players;
        let mut players_card = card().child(
            rect()
                .horizontal()
                .width(Size::fill())
                .main_align(Alignment::SpaceBetween)
                .cross_align(Alignment::Center)
                .child(card_title(t("oneclient.server.players.title")))
                .child(
                    label()
                        .text(tf("oneclient.server.players.count", &[&players.len()]))
                        .font_size(text_size(12.))
                        .color(colors::fg_secondary()),
                ),
        );
        if players.is_empty() {
            players_card = players_card.child(
                label()
                    .text(t("oneclient.server.players.empty"))
                    .font_size(text_size(12.))
                    .color(colors::fg_secondary()),
            );
        } else {
            players_card = players_card.child(
                rect()
                    .horizontal()
                    .width(Size::fill())
                    .content(Content::wrap_spacing(8.))
                    .spacing(8.)
                    .children(players.iter().map(|name| {
                        rect()
                            .horizontal()
                            .cross_align(Alignment::Center)
                            .spacing(6.)
                            .padding(Gaps::new_symmetric(5., 10.))
                            .corner_radius(rounded(999.))
                            .background(colors::component_bg())
                            .border(border_all_color(1., colors::component_border()))
                            .child(
                                Icon::new(IconType::Users01)
                                    .size(13.)
                                    .color(colors::fg_secondary()),
                            )
                            .child(
                                label()
                                    .text(name.clone())
                                    .font_size(text_size(13.))
                                    .color(colors::fg_primary()),
                            )
                            .into_element()
                    })),
            );
        }

        // ---------------------------------------------------------------- console
        let logs = &snapshot.logs;
        let console_output: Element = if logs.is_empty() {
            rect()
                .width(Size::fill())
                .height(Size::px(260.))
                .center()
                .child(
                    label()
                        .text(t("oneclient.server.console.empty"))
                        .font_size(text_size(12.))
                        .color(colors::fg_secondary()),
                )
                .into_element()
        } else {
            ScrollArea::new()
                .width(Size::fill())
                .height(Size::px(260.))
                .stick_bottom(true)
                .padding(Gaps::new_all(10.))
                .spacing(2.)
                .children(logs.iter().map(|line| {
                    label()
                        .text(line.clone())
                        .width(Size::fill())
                        .font_family(theme::mono_font())
                        .font_size(text_size(11.))
                        .color(log_color(line))
                        .into_element()
                }))
                .into_element()
        };

        let command_empty = command.read().trim().is_empty();
        let command_input = TextInput::new(command)
            .compact()
            .width(Size::flex(1.0))
            .enabled(running && !stopping)
            .placeholder(t("oneclient.server.console.placeholder"))
            .on_submit(move |text: String| send_console_line(text, command, notice));

        let console_card = card()
            .child(card_title(t("oneclient.server.console.title")))
            .child(
                rect()
                    .width(Size::fill())
                    .corner_radius(rounded(10.))
                    .background(colors::page())
                    .border(border_all_color(1., colors::component_border()))
                    .overflow(Overflow::Clip)
                    .child(console_output),
            )
            .child(
                rect()
                    .horizontal()
                    .width(Size::fill())
                    .content(Content::Flex)
                    .cross_align(Alignment::Center)
                    .spacing(8.)
                    .child(command_input)
                    .child(
                        Button::new()
                            .primary()
                            .enabled(running && !stopping && !command_empty)
                            .on_press(move |_| {
                                let line = (*command.peek()).clone();
                                send_console_line(line, command, notice);
                            })
                            .child(Icon::new(IconType::Send01).size(14.))
                            .text(t("oneclient.server.action.send")),
                    ),
            )
            .child(
                label()
                    .text(t("oneclient.server.console.hint"))
                    .font_size(text_size(11.))
                    .color(colors::fg_secondary()),
            );

        // ----------------------------------------------------------------- config
        let mut version_options = self.versions.clone();
        let selected_version = version.read().clone();
        if version_options.is_empty() {
            version_options.push(selected_version.clone());
        }
        let version_options_for_click = version_options.clone();
        let version_dropdown = Dropdown::new(selected_version, version_options)
            .outlined()
            .width(Size::fill())
            .height(Size::px(34.))
            .on_select(move |idx: usize| {
                if let Some(picked) = version_options_for_click.get(idx) {
                    version.set(picked.clone());
                }
            });

        let port_input = TextInput::new(port)
            .compact()
            .placeholder("25565")
            .on_validate(validate_number)
            .width(Size::fill());
        let memory_input = TextInput::new(memory)
            .compact()
            .placeholder("2048")
            .on_validate(validate_number)
            .width(Size::fill());
        let players_input = TextInput::new(max_players)
            .compact()
            .placeholder("20")
            .on_validate(validate_number)
            .width(Size::fill());
        let motd_input = TextInput::new(motd)
            .compact()
            .placeholder("A OneClient server")
            .width(Size::fill());

        let difficulty_value = difficulty.read().clone();
        let difficulty_options: Vec<String> = DIFFICULTIES
            .iter()
            .map(|key| difficulty_label(key).to_string())
            .collect();
        let selected_difficulty = difficulty_label(&difficulty_value).to_string();
        let difficulty_dropdown = Dropdown::new(selected_difficulty, difficulty_options)
            .outlined()
            .width(Size::fill())
            .height(Size::px(34.))
            .on_select(move |idx: usize| {
                if let Some(key) = DIFFICULTIES.get(idx) {
                    difficulty.set((*key).to_string());
                }
            });

        let gamemode_value = gamemode.read().clone();
        let gamemode_options: Vec<String> = GAMEMODES
            .iter()
            .map(|key| gamemode_label(key).to_string())
            .collect();
        let selected_gamemode = gamemode_label(&gamemode_value).to_string();
        let gamemode_dropdown = Dropdown::new(selected_gamemode, gamemode_options)
            .outlined()
            .width(Size::fill())
            .height(Size::px(34.))
            .on_select(move |idx: usize| {
                if let Some(key) = GAMEMODES.get(idx) {
                    gamemode.set((*key).to_string());
                }
            });

        let online_mode_on_value = *online_mode.read();
        let pvp_on = *pvp.read();
        let white_list_on = *white_list.read();
        let eula_on = *eula.read();
        let online_mode_toggle = toggle_controlled(
            online_mode_on_value,
            (move |()| online_mode.set(!online_mode_on_value)).into(),
        );
        let pvp_toggle = toggle_controlled(
            pvp_on,
            (move |()| pvp.set(!pvp_on)).into(),
        );
        let white_list_toggle = toggle_controlled(
            white_list_on,
            (move |()| white_list.set(!white_list_on)).into(),
        );
        let eula_toggle = toggle_controlled(
            eula_on,
            (move |()| eula.set(!eula_on)).into(),
        );

        let config_card = card()
            .child(card_title(t("oneclient.server.config.title")))
            .child(
                label()
                    .text(t("oneclient.server.config.description"))
                    .font_size(text_size(12.))
                    .color(colors::fg_secondary()),
            )
            .child(
                rect()
                    .horizontal()
                    .width(Size::fill())
                    .content(Content::Flex)
                    .spacing(16.)
                    .cross_align(Alignment::Start)
                    .child(field_column(
                        t("oneclient.server.config.version"),
                        t("oneclient.server.config.version_hint"),
                        version_dropdown,
                    ))
                    .child(field_column(
                        t("oneclient.server.config.port"),
                        t("oneclient.server.config.port_hint"),
                        port_input,
                    )),
            )
            .child(
                rect()
                    .horizontal()
                    .width(Size::fill())
                    .content(Content::Flex)
                    .spacing(16.)
                    .cross_align(Alignment::Start)
                    .child(field_column(
                        t("oneclient.server.config.memory"),
                        t("oneclient.server.config.memory_hint"),
                        memory_input,
                    ))
                    .child(field_column(
                        t("oneclient.server.config.max_players"),
                        t("oneclient.server.config.max_players_hint"),
                        players_input,
                    )),
            )
            .child(
                rect()
                    .horizontal()
                    .width(Size::fill())
                    .content(Content::Flex)
                    .child(field_column(
                        t("oneclient.server.config.motd"),
                        t("oneclient.server.config.motd_hint"),
                        motd_input,
                    )),
            )
            .child(
                rect()
                    .horizontal()
                    .width(Size::fill())
                    .content(Content::Flex)
                    .spacing(16.)
                    .cross_align(Alignment::Start)
                    .child(field_column(
                        t("oneclient.server.config.difficulty"),
                        "",
                        difficulty_dropdown,
                    ))
                    .child(field_column(
                        t("oneclient.server.config.gamemode"),
                        "",
                        gamemode_dropdown,
                    )),
            )
            .child(
                rect()
                    .horizontal()
                    .width(Size::fill())
                    .content(Content::Flex)
                    .spacing(16.)
                    .cross_align(Alignment::Center)
                    .child(toggle_field(
                        t("oneclient.server.config.online_mode"),
                        t("oneclient.server.config.online_mode_desc"),
                        online_mode_toggle,
                    ))
                    .child(toggle_field(
                        t("oneclient.server.config.pvp"),
                        t("oneclient.server.config.pvp_desc"),
                        pvp_toggle,
                    )),
            )
            .child(
                rect()
                    .horizontal()
                    .width(Size::fill())
                    .content(Content::Flex)
                    .spacing(16.)
                    .cross_align(Alignment::Center)
                    .child(toggle_field(
                        t("oneclient.server.config.whitelist"),
                        t("oneclient.server.config.whitelist_desc"),
                        white_list_toggle,
                    ))
                    .child(toggle_field(
                        t("oneclient.server.config.eula"),
                        t("oneclient.server.config.eula_desc"),
                        eula_toggle,
                    )),
            )
            .child(
                rect()
                    .horizontal()
                    .width(Size::fill())
                    .spacing(8.)
                    .cross_align(Alignment::Center)
                    .child(
                        Button::new()
                            .primary()
                            .enabled(!busy_now)
                            .on_press(move |_| {
                                if *busy.peek() {
                                    return;
                                }
                                busy.set(true);
                                notice.set(None);
                                spawn(async move {
                                    let result = save_config(draft).await;
                                    apply_result(result, "oneclient.server.notice.saved", notice);
                                    busy.set(false);
                                });
                            })
                            .child(Icon::new(IconType::Check).size(14.))
                            .text(t("oneclient.server.action.save")),
                    )
                    .child(
                        label()
                            .text(t("oneclient.server.config.save_hint"))
                            .font_size(text_size(11.))
                            .color(colors::fg_secondary()),
                    ),
            );

        // ----------------------------------------------------------------- footer
        let java_text = match snapshot.java_major {
            Some(major) => format!("Java {major}"),
            None => t("oneclient.server.config.java_unknown").to_string(),
        };
        let folder_card = card()
            .child(
                label()
                    .text(t("oneclient.server.config.folder"))
                    .font_size(text_size(14.))
                    .font_weight(FontWeight::MEDIUM)
                    .color(colors::fg_primary()),
            )
            .child(
                rect()
                    .horizontal()
                    .width(Size::fill())
                    .content(Content::Flex)
                    .cross_align(Alignment::Center)
                    .spacing(10.)
                    .child(
                        label()
                            .text(snapshot.data_dir.clone())
                            .width(Size::flex(1.0))
                            .max_lines(2)
                            .font_family(theme::mono_font())
                            .font_size(text_size(11.))
                            .color(colors::fg_secondary()),
                    )
                    .child(open_folder_button(PathBuf::from(snapshot.data_dir.clone()))),
            )
            .child(
                rect()
                    .horizontal()
                    .width(Size::fill())
                    .cross_align(Alignment::Center)
                    .spacing(6.)
                    .child(
                        label()
                            .text(t("oneclient.server.config.java"))
                            .font_size(text_size(12.))
                            .color(colors::fg_secondary()),
                    )
                    .child(
                        label()
                            .text(java_text)
                            .font_size(text_size(12.))
                            .color(colors::fg_primary()),
                    ),
            );

        ScrollArea::new()
            .width(Size::fill())
            .height(Size::fill())
            .child(
                rect()
                    .vertical()
                    .width(Size::fill())
                    .padding(Gaps::new(0., 40., 40., 40.))
                    .spacing(18.)
                    .child(header)
                    .child(control_card)
                    .child(share_card)
                    .child(players_card)
                    .child(console_card)
                    .child(config_card)
                    .child(folder_card),
            )
            .into_element()
    }
}
