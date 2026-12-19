use std::path::{Path, PathBuf};

use bytes::Bytes;
use freya::prelude::*;
use oneclient_cluster::Cluster;
use uuid::Uuid;

use crate::components::{
    Button, Icon, IconType, PlayerModel, ScrollArea, SegmentedControl, Segment, centered_spinner,
    dropped_skin,
};
use crate::hooks::{
    Actions, query_is_loading, settled_or_loading, try_default_account, use_clusters,
    use_current_account, use_dispatch,
};
use crate::i18n::{t, tf};
use crate::theme::{colors, rounded, text_size};
use crate::ui::{border_all_color, centered_note};
use crate::AppAssets;

#[derive(PartialEq)]
pub struct Skins;

impl Component for Skins {
    fn render(&self) -> impl IntoElement {
        let current = use_current_account();
        let account = try_default_account(&current);

        let body = match account {
            Some(account) => SkinsBody {
                account_id: account.id,
                username: account.username,
            }
            .into_element(),
            None if query_is_loading(&current) => centered_spinner(t("oneclient.skins.account.loading")),
            None => centered_note(t("oneclient.skins.account.signed_out")),
        };

        rect().width(Size::fill()).height(Size::fill()).child(body)
    }
}

fn read_skin_file(path: &Path) -> Result<Vec<u8>, String> {
    let bytes = std::fs::read(path).map_err(|err| format!("could not read file: {err}"))?;
    crate::skins::validate_skin_png(&bytes)?;
    Ok(bytes)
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

#[derive(PartialEq)]
struct SkinsBody {
    account_id: Uuid,
    username: String,
}

impl Component for SkinsBody {
    fn render(&self) -> impl IntoElement {
        let account_id = self.account_id;
        let username = self.username.clone();
        let dispatch = use_dispatch();
        let clusters_query = use_clusters();
        let clusters = settled_or_loading(&clusters_query).unwrap_or_default();

        let mut skin_bytes = use_state(|| None::<Vec<u8>>);
        let mut slim = use_state(|| false);
        let mut status = use_state(|| None::<String>);
        let mut busy = use_state(|| false);
        let mut public_url = use_state(|| None::<String>);
        let revision = use_state(|| 0u32);

        // Load the locally saved copy whenever the active account changes.
        let account_key = format!("{account_id}:{username}");
        use_side_effect_with_deps(&account_key, move |_key: &String| {
            let loaded = crate::skins::load_local_skin(account_id);
            match loaded {
                Some((bytes, meta)) => {
                    skin_bytes.set(Some(bytes));
                    slim.set(meta.slim);
                    public_url.set(Some(meta.url));
                }
                None => {
                    skin_bytes.set(None);
                    slim.set(false);
                    public_url.set(None);
                }
            }
            status.set(None);
            busy.set(false);
        });

        // A dropped skin file opens this page (see file_drop.rs).
        let dropped = dropped_skin().read().clone();
        use_side_effect_with_deps(&dropped, move |path: &Option<PathBuf>| {
            let Some(path) = path else {
                return;
            };
            match read_skin_file(path) {
                Ok(bytes) => {
                    skin_bytes.set(Some(bytes));
                    status.set(Some(t("oneclient.skins.status.file_loaded").into()));
                }
                Err(err) => {
                    status.set(Some(tf("oneclient.skins.status.file_error", &[&err])));
                }
            }
            dropped_skin().set(None);
        });

        let _revision = *revision.read();
        let bytes_for_preview = skin_bytes.read().clone();
        let slim_now = *slim.read();
        let status_now = status.read().clone();
        let public_url_now = public_url.read().clone();
        let is_busy = *busy.read();
        let has_skin = bytes_for_preview.is_some();
        let mut skin_bytes = skin_bytes;
        let mut slim = slim;
        let mut status = status;
        let mut revision = revision;

        let mut preview = PlayerModel::new(account_id.to_string())
            .draggable(true)
            .width(Size::fill())
            .height(Size::fill());
        if let Some(bytes) = bytes_for_preview {
            preview = preview.skin(Some((Bytes::from(bytes), slim_now)));
        }

        let choose_state = (
            skin_bytes,
            status,
            slim,
        );
        let choose_click = {
            let (mut skin_bytes, mut status, _slim) = choose_state;
            move |_| {
                spawn(async move {
                    if let Some(handle) = rfd::AsyncFileDialog::new()
                        .set_title(t("oneclient.skins.choose.file"))
                        .add_filter("PNG", &["png"])
                        .pick_file()
                        .await
                    {
                        match read_skin_file(handle.path()) {
                            Ok(bytes) => {
                                skin_bytes.set(Some(bytes));
                                status.set(Some(t("oneclient.skins.status.file_loaded").into()));
                            }
                            Err(err) => {
                                status.set(Some(tf("oneclient.skins.status.file_error", &[&err])));
                            }
                        }
                    }
                });
            }
        };

        let steve_bytes = AppAssets::get_bytes("steve.png");
        let alex_bytes = AppAssets::get_bytes("alex.png");
        let steve_click = {
            move |_| {
                skin_bytes.set(steve_bytes.as_ref().map(|bytes| bytes.to_vec()));
                slim.set(false);
                status.set(None);
            }
        };
        let alex_click = {
            move |_| {
                skin_bytes.set(alex_bytes.as_ref().map(|bytes| bytes.to_vec()));
                slim.set(true);
                status.set(None);
            }
        };

        let publish_click = {
            let dispatch = dispatch.clone();
            let username = username.clone();
            let clusters = clusters.clone();
            move |_| {
                if *busy.peek() {
                    return;
                }
                let Some(bytes) = skin_bytes.read().clone() else {
                    status.set(Some(t("oneclient.skins.status.no_skin").into()));
                    return;
                };
                let slim_now = *slim.peek();
                if let Err(err) = crate::skins::validate_skin_png(&bytes) {
                    status.set(Some(tf("oneclient.skins.status.file_error", &[&err])));
                    return;
                }
                busy.set(true);
                status.set(Some(t("oneclient.skins.status.publishing").into()));
                let dispatch = dispatch.clone();
                let username = username.clone();
                let clusters = clusters.clone();
                spawn(async move {
                    match crate::skins::publish_skin(account_id, &username, &bytes, slim_now).await {
                        Ok(meta) => {
                            public_url.set(Some(meta.url.clone()));
                            let modded_dirs = crate::skins::unique_modded_dirs(&clusters);
                            let vanilla_count = clusters
                                .iter()
                                .filter(|cluster| !cluster.mc_loader.is_modded())
                                .count();
                            let mut enabled = 0usize;
                            let mut install = Vec::new();
                            for (dir, cluster_id) in modded_dirs {
                                match crate::skins::enable_source_for_game_dir(&dir) {
                                    Ok(()) => {
                                        enabled += 1;
                                        if !crate::skins::has_custom_skin_loader(&dir) {
                                            install.push(cluster_id);
                                        }
                                    }
                                    Err(err) => {
                                        tracing::warn!(%err, dir = %dir.display(), "could not enable shared skins");
                                    }
                                }
                            }
                            for cluster_id in install {
                                dispatch.install_missing_mod(
                                    cluster_id,
                                    crate::skins::CUSTOM_SKIN_LOADER_PROJECT_ID.to_string(),
                                    crate::skins::CUSTOM_SKIN_LOADER_NAME.to_string(),
                                    None,
                                );
                            }
                            let next = revision.peek().wrapping_add(1);
                            *revision.write() = next;
                            busy.set(false);
                            status.set(Some(if enabled == 0 {
                                tf("oneclient.skins.status.published_no_instances", &[&username])
                            } else {
                                tf(
                                    "oneclient.skins.status.published",
                                    &[&username, &enabled, &vanilla_count],
                                )
                            }));
                        }
                        Err(err) => {
                            busy.set(false);
                            status.set(Some(tf("oneclient.skins.status.failed", &[&err])));
                        }
                    }
                });
            }
        };

        let enable_all = {
            let dispatch = dispatch.clone();
            let clusters = clusters.clone();
            move |_| {
                let dirs = crate::skins::unique_modded_dirs(&clusters);
                let mut install = Vec::new();
                for (dir, cluster_id) in dirs {
                    if let Err(err) = crate::skins::enable_source_for_game_dir(&dir) {
                        status.set(Some(tf("oneclient.skins.status.enable_failed", &[&err])));
                        continue;
                    }
                    if !crate::skins::has_custom_skin_loader(&dir) {
                        install.push(cluster_id);
                    }
                }
                for cluster_id in install {
                    dispatch.install_missing_mod(
                        cluster_id,
                        crate::skins::CUSTOM_SKIN_LOADER_PROJECT_ID.to_string(),
                        crate::skins::CUSTOM_SKIN_LOADER_NAME.to_string(),
                        None,
                    );
                }
                let next = revision.peek().wrapping_add(1);
                *revision.write() = next;
                status.set(Some(t("oneclient.skins.status.enabled").into()));
            }
        };

        let mut cluster_cards: Vec<Element> = Vec::new();
        let mut has_modded = false;
        for cluster in &clusters {
            let row = cluster_row(
                cluster,
                &dispatch,
                status,
                revision,
                &mut has_modded,
            );
            cluster_cards.push(row);
        }

        let preview_label = if slim_now {
            t("oneclient.skins.preview.slim")
        } else {
            t("oneclient.skins.preview.classic")
        };

        let status_color = status_now
            .as_ref()
            .map_or(colors::fg_secondary(), |_| colors::fg_primary());

        ScrollArea::new()
            .width(Size::fill())
            .height(Size::fill())
            .child(
                rect()
                    .vertical()
                    .width(Size::fill())
                    .padding(Gaps::new(0., 40., 40., 40.))
                    .spacing(24.)
                    .child(
                        rect()
                            .vertical()
                            .spacing(4.)
                            .child(
                                label()
                                    .text(t("oneclient.skins.title"))
                                    .font_size(text_size(32.))
                                    .font_weight(FontWeight::BOLD)
                                    .color(colors::fg_primary()),
                            )
                            .child(
                                label()
                                    .text(t("oneclient.skins.description"))
                                    .font_size(text_size(13.))
                                    .color(colors::fg_secondary()),
                            )
                            .child(
                                label()
                                    .text(tf("oneclient.skins.account.playing_as", &[&username]))
                                    .font_size(text_size(12.))
                                    .color(colors::fg_secondary()),
                            ),
                    )
                    .child(
                        rect()
                            .horizontal()
                            .width(Size::fill())
                            .spacing(24.)
                            .cross_align(Alignment::Start)
                            .child(
                                card()
                                    .width(Size::px(280.))
                                    .height(Size::auto())
                                    .child(
                                        rect()
                                            .width(Size::fill())
                                            .height(Size::px(300.))
                                            .corner_radius(rounded(12.))
                                            .background(colors::component_bg())
                                            .child(preview),
                                    )
                                    .child(
                                        label()
                                            .text(preview_label)
                                            .width(Size::fill())
                                            .font_size(text_size(12.))
                                            .color(colors::fg_secondary()),
                                    ),
                            )
                            .child(
                                rect()
                                    .vertical()
                                    .width(Size::flex(1.0))
                                    .spacing(16.)
                                    .child(
                                        card()
                                            .child(
                                                label()
                                                    .text(t("oneclient.skins.choose.title"))
                                                    .font_size(text_size(16.))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .color(colors::fg_primary()),
                                            )
                                            .child(
                                                rect()
                                                    .horizontal()
                                                    .width(Size::fill())
                                                    .spacing(8.)
                                                    .child(
                                                        Button::new()
                                                            .secondary()
                                                            .on_press(choose_click)
                                                            .child(Icon::new(IconType::Folder).size(14.))
                                                            .text(t("oneclient.skins.choose.file")),
                                                    )
                                                    .child(
                                                        Button::new()
                                                            .secondary()
                                                            .on_press(steve_click)
                                                            .text(t("oneclient.skins.choose.steve")),
                                                    )
                                                    .child(
                                                        Button::new()
                                                            .secondary()
                                                            .on_press(alex_click)
                                                            .text(t("oneclient.skins.choose.alex")),
                                                    ),
                                            )
                                            .child(
                                                label()
                                                    .text(t("oneclient.skins.choose.hint"))
                                                    .font_size(text_size(12.))
                                                    .color(colors::fg_secondary()),
                                            ),
                                    )
                                    .child(
                                        card()
                                            .child(
                                                label()
                                                    .text(t("oneclient.skins.model.title"))
                                                    .font_size(text_size(16.))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .color(colors::fg_primary()),
                                            )
                                            .child(
                                                SegmentedControl::new(slim)
                                                    .segment(
                                                        Segment::new(false)
                                                            .label(t("oneclient.skins.model.classic")),
                                                    )
                                                    .segment(
                                                        Segment::new(true)
                                                            .label(t("oneclient.skins.model.slim")),
                                                    ),
                                            ),
                                    )
                                    .child(
                                        card()
                                            .child(
                                                Button::new()
                                                    .primary()
                                                    .enabled(!is_busy && has_skin)
                                                    .on_press(publish_click)
                                                    .child(Icon::new(IconType::Users01).size(14.))
                                                    .text(if is_busy {
                                                        t("oneclient.skins.publishing")
                                                    } else {
                                                        t("oneclient.skins.publish")
                                                    }),
                                            )
                                            .maybe_child(status_now.map(|message| {
                                                label()
                                                    .text(message)
                                                    .width(Size::fill())
                                                    .font_size(text_size(12.))
                                                    .max_lines(4)
                                                    .color(status_color)
                                            }))
                                            .maybe_child(public_url_now.map(|url| {
                                                label()
                                                    .text(tf("oneclient.skins.public_link", &[&url]))
                                                    .width(Size::fill())
                                                    .font_size(text_size(11.))
                                                    .max_lines(2)
                                                    .color(colors::fg_secondary())
                                            })),
                                    )
                                    .child(
                                        card()
                                            .child(
                                                label()
                                                    .text(t("oneclient.skins.visibility.title"))
                                                    .font_size(text_size(14.))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .color(colors::fg_primary()),
                                            )
                                            .child(
                                                label()
                                                    .text(t("oneclient.skins.visibility.body"))
                                                    .width(Size::fill())
                                                    .font_size(text_size(12.))
                                                    .max_lines(6)
                                                    .color(colors::fg_secondary()),
                                            ),
                                    ),
                            ),
                    )
                    .child(
                        rect()
                            .vertical()
                            .width(Size::fill())
                            .spacing(12.)
                            .child(
                                rect()
                                    .horizontal()
                                    .width(Size::fill())
                                    .content(Content::Flex)
                                    .cross_align(Alignment::Center)
                                    .spacing(12.)
                                    .child(
                                        rect()
                                            .vertical()
                                            .width(Size::flex(1.0))
                                            .spacing(2.)
                                            .child(
                                                label()
                                                    .text(t("oneclient.skins.instances.title"))
                                                    .font_size(text_size(20.))
                                                    .font_weight(FontWeight::BOLD)
                                                    .color(colors::fg_primary()),
                                            )
                                            .child(
                                                label()
                                                    .text(t("oneclient.skins.instances.description"))
                                                    .font_size(text_size(12.))
                                                    .color(colors::fg_secondary()),
                                            ),
                                    )
                                    .maybe_child(has_modded.then(|| {
                                        Button::new()
                                            .secondary()
                                            .small()
                                            .on_press(enable_all)
                                            .text(t("oneclient.skins.instances.enable_all"))
                                    })),
                            )
                            .child(if cluster_cards.is_empty() {
                                centered_note(t("oneclient.skins.instances.empty"))
                            } else {
                                rect()
                                    .vertical()
                                    .width(Size::fill())
                                    .spacing(8.)
                                    .children(cluster_cards)
                                    .into_element()
                            }),
                    ),
            )
    }
}

fn cluster_row(
    cluster: &Cluster,
    dispatch: &Actions,
    mut status: State<Option<String>>,
    mut revision: State<u32>,
    has_modded: &mut bool,
) -> Element {
    let modded = cluster.mc_loader.is_modded();
    if modded {
        *has_modded = true;
    }
    let game_dir = cluster.game_dir().ok();
    let enabled = modded
        && game_dir
            .as_ref()
            .is_some_and(|dir| crate::skins::source_enabled(dir));
    let csl_installed = modded
        && game_dir
            .as_ref()
            .is_some_and(|dir| crate::skins::has_custom_skin_loader(dir));

    let mut row = rect()
        .horizontal()
        .width(Size::fill())
        .content(Content::Flex)
        .cross_align(Alignment::Center)
        .spacing(12.)
        .padding(Gaps::new_symmetric(12., 14.))
        .corner_radius(rounded(10.))
        .background(colors::page_elevated())
        .border(border_all_color(1., colors::component_border()))
        .child(
            rect()
                .vertical()
                .width(Size::flex(1.0))
                .spacing(2.)
                .child(
                    label()
                        .text(cluster.name.clone())
                        .font_size(text_size(14.))
                        .font_weight(FontWeight::MEDIUM)
                        .max_lines(1)
                        .color(colors::fg_primary()),
                )
                .child(
                    label()
                        .text(format!(
                            "{}  -  {}",
                            cluster.mc_version,
                            cluster.mc_loader.real_name()
                        ))
                        .font_size(text_size(11.))
                        .color(colors::fg_secondary()),
                ),
        );

    if !modded {
        row = row.child(
            label()
                .text(t("oneclient.skins.instances.vanilla"))
                .font_size(text_size(12.))
                .color(colors::fg_secondary()),
        );
        return row.into_element();
    }

    let status_key = if enabled && csl_installed {
        "oneclient.skins.instances.enabled_installed"
    } else if enabled {
        "oneclient.skins.instances.enabled_pending"
    } else {
        "oneclient.skins.instances.disabled"
    };
    row = row.child(
        label()
            .text(t(status_key))
            .font_size(text_size(12.))
            .color(if enabled {
                colors::fg_primary()
            } else {
                colors::fg_secondary()
            }),
    );

    let Some(dir) = game_dir else {
        return row.into_element();
    };
    let cluster_id = cluster.id;

    if enabled {
        let dir_off = dir.clone();
        row = row.child(
            Button::new()
                .secondary()
                .small()
                .on_press(move |_| {
                    match crate::skins::disable_source_for_game_dir(&dir_off) {
                        Ok(()) => status.set(Some(t("oneclient.skins.status.disabled").into())),
                        Err(err) => {
                            status.set(Some(tf("oneclient.skins.status.enable_failed", &[&err])))
                        }
                    }
                    let next = revision.peek().wrapping_add(1);
                    *revision.write() = next;
                })
                .text(t("oneclient.skins.instances.disable")),
        );
        if !csl_installed {
            let dispatch = dispatch.clone();
            row = row.child(
                Button::new()
                    .secondary()
                    .small()
                    .on_press(move |_| {
                        dispatch.install_missing_mod(
                            cluster_id,
                            crate::skins::CUSTOM_SKIN_LOADER_PROJECT_ID.to_string(),
                            crate::skins::CUSTOM_SKIN_LOADER_NAME.to_string(),
                            None,
                        );
                    })
                    .text(t("oneclient.skins.instances.install")),
            );
        }
    } else {
        let dir_on = dir.clone();
        let dispatch = dispatch.clone();
        row = row.child(
            Button::new()
                .primary()
                .small()
                .on_press(move |_| {
                    match crate::skins::enable_source_for_game_dir(&dir_on) {
                        Ok(()) => status.set(Some(t("oneclient.skins.status.enabled").into())),
                        Err(err) => {
                            status.set(Some(tf("oneclient.skins.status.enable_failed", &[&err])))
                        }
                    }
                    let next = revision.peek().wrapping_add(1);
                    *revision.write() = next;
                    if !crate::skins::has_custom_skin_loader(&dir_on) {
                        dispatch.install_missing_mod(
                            cluster_id,
                            crate::skins::CUSTOM_SKIN_LOADER_PROJECT_ID.to_string(),
                            crate::skins::CUSTOM_SKIN_LOADER_NAME.to_string(),
                            None,
                        );
                    }
                })
                .text(t("oneclient.skins.instances.enable")),
        );
    }

    row.into_element()
}
