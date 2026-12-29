//! "Insert script into objects": the window opened from the Contents tab to
//! add one inventory script to every object item in the selected container.
//! An Aurora addition; the job itself is [`crate::build::contents_script`].

use super::common::{BODY, SMALL, section};
use crate::build::BuildTool;
use crate::build::contents_script::{Skip, scan, script_usable};
use crate::theme::Palette;
use crate::ui::widgets::{self, Floater};
use crate::world::World;
use crate::world::inventory::Inventory;
use crate::world::inventory::actions as rules;
use aurora_net::inventory::InvItem;
use egui::{RichText, Vec2};
use std::time::{Duration, Instant};
use uuid::Uuid;

#[derive(Clone)]
pub struct Candidate {
    pub id: Uuid,
    pub name: String,
    pub path: String,
    search: String,
    item: InvItem,
}

pub struct State {
    pub open: bool,
    pub job: Option<crate::build::contents_script::Job>,
    pub status: String,
    pub filter: String,
    pub selected: Option<Uuid>,
    pub run: bool,
    pub message: String,
    loaded: bool,
    fetch_poll: Option<Instant>,
    generation: Option<u64>,
    last_filter: Option<String>,
    candidates: Vec<Candidate>,
    visible: Vec<usize>,
    pub(crate) focus: bool,
    demo_opened: bool,
    demo_started: bool,
}

impl Default for State {
    fn default() -> Self {
        Self {
            open: false,
            job: None,
            status: String::new(),
            filter: String::new(),
            selected: None,
            run: true,
            message: String::new(),
            loaded: false,
            fetch_poll: None,
            generation: None,
            last_filter: None,
            candidates: Vec::new(),
            visible: Vec::new(),
            focus: false,
            demo_opened: false,
            demo_started: false,
        }
    }
}

fn inventory_path(inv: &Inventory, mut folder: Uuid) -> String {
    let mut parts = Vec::new();
    let mut seen = std::collections::HashSet::new();
    while seen.insert(folder) {
        let Some(f) = inv.folders.get(&folder) else { break };
        parts.push(crate::ui::inventory::folder_name(inv, folder));
        if folder == inv.root || folder == inv.lib_root || f.info.parent.is_nil() {
            break;
        }
        folder = f.info.parent;
    }
    parts.reverse();
    parts.join(" / ")
}

fn rebuild_candidates(state: &mut State, inv: &Inventory) {
    state.candidates.clear();
    for item in inv.items.values() {
        if item.asset_type != 10 || rules::in_type(inv, item.id, 14) {
            continue;
        }
        let path = inventory_path(inv, item.parent);
        let name = item.name.clone();
        let search = format!("{} {}", name, path).to_lowercase();
        state.candidates.push(Candidate {
            id: item.id,
            name,
            path,
            search,
            item: item.clone(),
        });
    }
    state.candidates.sort_by(|a, b| {
        crate::natural_order::key(&a.name)
            .cmp(&crate::natural_order::key(&b.name))
            .then_with(|| a.path.cmp(&b.path))
            .then_with(|| a.id.cmp(&b.id))
    });
    state.generation = Some(inv.generation);
    state.last_filter = None;
}

fn update_visible(state: &mut State) {
    let filter = state.filter.trim().to_lowercase();
    if state.last_filter.as_deref() == Some(filter.as_str()) {
        return;
    }
    state.visible = state
        .candidates
        .iter()
        .enumerate()
        .filter_map(|(i, c)| c.search.contains(&filter).then_some(i))
        .collect();
    if state
        .selected
        .is_some_and(|id| !state.visible.iter().any(|i| state.candidates[*i].id == id))
    {
        state.selected = None;
    }
    state.last_filter = Some(filter);
}

fn preview_text(tool: &BuildTool, world: &World, container: Uuid) -> (usize, usize, bool) {
    let Some(inv) = tool
        .contents
        .objects
        .get(&container)
        .filter(|inv| !inv.loading && inv.requested.is_some())
    else {
        return (0, 0, false);
    };
    let (eligible, skipped) = scan(&inv.items, world.agent_id, world.groups.active);
    (eligible.len(), skipped.len(), true)
}

fn skip_summary(skipped: &[(String, Skip)]) -> String {
    let mut counts: Vec<(Skip, usize)> = Vec::new();
    for (_, reason) in skipped {
        if let Some((_, n)) = counts.iter_mut().find(|(r, _)| r == reason) {
            *n += 1;
        } else {
            counts.push((*reason, 1));
        }
    }
    counts
        .into_iter()
        .map(|(reason, n)| format!("{} × {n}", reason.label()))
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn show(ctx: &egui::Context, p: &Palette, tool: &mut BuildTool, world: &mut World) {
    let demo_mode = crate::build::contents_script::demo::mode();
    if demo_mode.is_some() && !tool.ui.contents_script.open && !tool.ui.contents_script.demo_opened {
        tool.ui.contents_script.open = true;
        tool.ui.contents_script.demo_opened = true;
    }
    if !tool.ui.contents_script.open {
        return;
    }
    let target = tool.contents_target(world).and_then(|idx| {
        let o = world.objects.get(idx)?;
        Some((idx, o.full_id))
    });
    let container = target.map(|(_, id)| id);
    let container_name = tool
        .props
        .get(&target.as_ref().map_or(Uuid::nil(), |(_, id)| *id))
        .map(|p| p.name.clone())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            target
                .as_ref()
                .and_then(|(idx, _)| world.objects.get(*idx).map(|o| o.text.lines().next().unwrap_or("").to_owned()))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| aurora_i18n::tr!("common-object").into())
        });
    let target_index = target.map(|(idx, _)| idx);
    let running = tool.ui.contents_script.job.is_some();
    let stoppable = tool.ui.contents_script.job.as_ref().is_some_and(|j| !j.stop_requested());

    // The inventory tree is fetched lazily, like the Move-to picker.
    {
        let state = &mut tool.ui.contents_script;
        if crate::build::contents_script::demo::mode().is_some() {
            crate::build::contents_script::demo::ensure_inventory(
                &mut world.inventory,
                world.agent_id,
                aurora_i18n::tr!("contents-script-demo-script"),
            );
        }
        let inv = &mut world.inventory;
        if !state.loaded && state.fetch_poll.is_none_or(|t| t.elapsed() >= Duration::from_millis(500)) {
            state.loaded = rules::request_tree(inv, inv.root);
            state.fetch_poll = Some(Instant::now());
        }
        if state.generation != Some(inv.generation) {
            rebuild_candidates(state, inv);
        }
        update_visible(state);
    }

    let (eligible, skipped_count, listing_ready) = container.map(|id| preview_text(tool, world, id)).unwrap_or((0, 0, false));
    let skipped_summary = container
        .and_then(|id| tool.contents.objects.get(&id))
        .filter(|inv| !inv.loading && inv.requested.is_some())
        .map(|inv| {
            let (_, skipped) = scan(&inv.items, world.agent_id, world.groups.active);
            skip_summary(&skipped)
        })
        .unwrap_or_default();
    if crate::build::contents_script::demo::run() && !tool.ui.contents_script.demo_started && tool.ui.contents_script.selected.is_none() {
        let script_id = crate::build::contents_script::demo::script_item_id();
        if tool.ui.contents_script.candidates.iter().any(|c| c.id == script_id) {
            tool.ui.contents_script.selected = Some(script_id);
        }
    }
    let selected_item: Option<InvItem> = tool
        .ui
        .contents_script
        .selected
        .and_then(|id| tool.ui.contents_script.candidates.iter().find(|c| c.id == id))
        .map(|c| c.item.clone());
    let selected_error = selected_item.as_ref().and_then(|item| script_usable(item, world.agent_id).err());

    let mut open = true;
    let mut apply = false;
    let mut stop = false;
    let mut close = false;
    let auto_apply = crate::build::contents_script::demo::run()
        && !tool.ui.contents_script.demo_started
        && !running
        && container.is_some()
        && listing_ready
        && eligible > 0
        && selected_item.is_some()
        && selected_error.is_none();
    if auto_apply {
        tool.ui.contents_script.demo_started = true;
    }
    let run = tool.ui.contents_script.run;
    let state = &mut tool.ui.contents_script;
    Floater::new(
        "contents_script",
        aurora_i18n::tr!("contents-script-title"),
        ctx.content_rect().center() - Vec2::new(230.0, 200.0),
        Vec2::new(460.0, 400.0),
    )
    .fixed()
    .show(ctx, p, &mut open, |ui| {
        section(ui, p, &aurora_i18n::tr!("contents-script-heading", name = container_name.as_str()));
        if !listing_ready {
            ui.label(
                RichText::new(aurora_i18n::tr!("contents-script-reading"))
                    .size(SMALL)
                    .color(p.muted),
            );
        } else if container.is_none() || target_index.is_none() {
            ui.label(RichText::new(aurora_i18n::tr!("contents-script-no-container")).color(p.warn));
        } else {
            let mut text = aurora_i18n::tr!("contents-script-preview", eligible = eligible, skipped = skipped_count).to_string();
            if !skipped_summary.is_empty() {
                text.push(' ');
                text.push_str(&skipped_summary);
            }
            ui.label(RichText::new(text).size(SMALL).color(p.muted));
        }
        if !running && !state.status.is_empty() {
            ui.label(RichText::new(&state.status).size(SMALL).color(p.muted));
        }
        ui.add_space(4.0);
        if running {
            ui.label(RichText::new(&state.status).size(BODY));
        } else {
            let width = ui.available_width();
            let filter = widgets::search_field(ui, p, &mut state.filter, aurora_i18n::tr!("contents-script-filter"), width);
            if state.focus {
                filter.request_focus();
                state.focus = false;
            }
            update_visible(state);
            let list_height = 170.0;
            egui::Frame::new().fill(p.field).show(ui, |ui| {
                ui.set_min_height(list_height);
                if state.visible.is_empty() {
                    ui.label(
                        RichText::new(if state.loaded {
                            aurora_i18n::tr!("contents-script-no-scripts").to_string()
                        } else {
                            aurora_i18n::tr!("contents-script-loading-inventory").to_string()
                        })
                        .size(SMALL)
                        .color(p.muted),
                    );
                }
                crate::ui::scroll_area::ScrollArea::vertical()
                    .id_salt("contents_script_list")
                    .max_height(list_height)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        for &index in &state.visible {
                            let candidate = &state.candidates[index];
                            let selected = state.selected == Some(candidate.id);
                            let (rect, response) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 40.0), egui::Sense::click());
                            if selected {
                                ui.painter()
                                    .rect_filled(rect, ui.visuals().window_corner_radius, p.violet.gamma_multiply(0.35));
                            } else if response.hovered() {
                                ui.painter().rect_filled(rect, ui.visuals().window_corner_radius, p.raised);
                            }
                            for (text, offset, size, color) in [
                                (&candidate.name, egui::vec2(8.0, 3.0), 13.0, p.ink),
                                (&candidate.path, egui::vec2(8.0, 22.0), 11.0, p.muted),
                            ] {
                                let galley = egui::WidgetText::from(RichText::new(text).size(size).color(color)).into_galley(
                                    ui,
                                    Some(egui::TextWrapMode::Truncate),
                                    (rect.width() - 16.0).max(0.0),
                                    egui::TextStyle::Body,
                                );
                                ui.painter().galley(rect.min + offset, galley, color);
                            }
                            if response.clicked() {
                                state.selected = Some(candidate.id);
                                state.message.clear();
                            }
                        }
                    });
            });
            if let Some(item) = &selected_item {
                if let Some(error) = &selected_error {
                    ui.label(RichText::new(error).size(SMALL).color(p.warn));
                } else {
                    ui.label(
                        RichText::new(aurora_i18n::tr!("contents-script-selected", name = item.name.as_str()))
                            .size(SMALL)
                            .color(p.muted),
                    );
                }
            }
            widgets::checkbox(ui, p, &mut state.run, aurora_i18n::tr!("contents-script-run"));
            if !state.message.is_empty() {
                ui.label(RichText::new(&state.message).size(SMALL).color(p.warn));
            }
        }
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            if running {
                if ui
                    .add_enabled(stoppable, egui::Button::new(aurora_i18n::tr!("contents-script-stop")))
                    .clicked()
                {
                    stop = true;
                }
            } else {
                let can_apply = container.is_some()
                    && target_index.is_some()
                    && listing_ready
                    && eligible > 0
                    && selected_item.is_some()
                    && selected_error.is_none();
                if ui
                    .add_enabled(can_apply, egui::Button::new(aurora_i18n::tr!("contents-script-apply")))
                    .clicked()
                {
                    apply = true;
                }
            }
            if ui.button(aurora_i18n::tr!("contents-script-close")).clicked() {
                close = true;
            }
        });
    });
    tool.ui.contents_script.open = open && !close;
    tool.ui.contents_script.run = run;
    if stop && let Some(job) = tool.ui.contents_script.job.as_mut() {
        log::info!("contents script: Stop pressed");
        job.request_stop();
    }
    if (apply || auto_apply)
        && let Some(script) = selected_item
    {
        match tool.start_contents_script(world, &script, run) {
            Ok(()) => {
                tool.ui.contents_script.message.clear();
                tool.ui.contents_script.status = aurora_i18n::tr!("contents-script-reading").into();
            }
            Err(message) => tool.ui.contents_script.message = message,
        }
    }
}

/// Creates a candidate list for tests without a full window.
#[cfg(test)]
pub(crate) fn demo_candidates(inv: &Inventory) -> Vec<Candidate> {
    let mut state = State::default();
    rebuild_candidates(&mut state, inv);
    state.candidates
}
