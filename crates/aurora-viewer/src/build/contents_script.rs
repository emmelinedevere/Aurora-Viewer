//! Batch insert a script into the object items of a container's contents.
//!
//! An Aurora addition: no reference viewer adds a script to every object
//! stored inside another object. Each object item is rezzed above its
//! container from the container's task contents, given the chosen inventory
//! script with RezScript, saved back into the container, and the temporary
//! copy deleted. The save-back transaction follows
//! [`super::deep_perms`] (whose helpers for arrival, save confirmation and
//! serial movement are reused): an original item is removed only once a
//! saved item of its name is listed, and Stop is safe at every stage.

use super::BuildTool;
use super::contents::{AT_LSL_TEXT, TaskInventory};
use super::deep_perms::{self, Failure, Saved};
use crate::world::World;
use crate::world::inventory::actions::{task_agent_mask, task_rez_allowed};
use crate::world::objects::ObjKey;
use aurora_net::build::{BuildCmd, TaskItem, derez, perm};
use aurora_net::inventory::InvItem;
use glam::Vec3;
use std::collections::{HashSet, VecDeque};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use uuid::Uuid;

#[path = "contents_script_demo.rs"]
pub mod demo;
#[cfg(test)]
#[path = "contents_script_tests.rs"]
mod tests;

const TRASH_FOLDER: i32 = 14;
const TIMEOUT: Duration = Duration::from_secs(30);
const ARRIVAL: Duration = Duration::from_secs(15);
const NAME_WAIT: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_secs(2);
const SERIAL_QUIET: Duration = Duration::from_secs(4);

/// Why an object item is not processed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Skip {
    NoCopy,
    NoModify,
    Coalesced,
}

impl Skip {
    pub fn label(self) -> String {
        match self {
            Self::NoCopy => aurora_i18n::tr!("contents-script-skip-no-copy").into(),
            Self::NoModify => aurora_i18n::tr!("contents-script-skip-no-modify").into(),
            Self::Coalesced => aurora_i18n::tr!("contents-script-skip-coalesced").into(),
        }
    }
}

/// Whether an object item in `container` may receive the script, or why not.
pub fn eligibility(item: &TaskItem, agent: Uuid, active_group: Uuid) -> Result<(), Skip> {
    if deep_perms::is_group(item) {
        return Err(Skip::Coalesced);
    }
    if !task_rez_allowed(item, agent, active_group) {
        return Err(Skip::NoCopy);
    }
    if task_agent_mask(item, agent) & perm::MODIFY == 0 {
        return Err(Skip::NoModify);
    }
    Ok(())
}

/// The object items of a listing, in listing order, split into eligible and
/// skipped items.
pub fn scan(items: &[TaskItem], agent: Uuid, active_group: Uuid) -> (Vec<TaskItem>, Vec<(String, Skip)>) {
    let mut eligible = Vec::new();
    let mut skipped = Vec::new();
    for item in items.iter().filter(|i| deep_perms::is_object(i)) {
        match eligibility(item, agent, active_group) {
            Ok(()) => eligible.push(item.clone()),
            Err(reason) => skipped.push((item.name.clone(), reason)),
        }
    }
    (eligible, skipped)
}

/// Whether the inventory item can be copied into every object.
pub fn script_usable(item: &InvItem, agent: Uuid) -> Result<(), String> {
    if item.asset_type != i32::from(AT_LSL_TEXT) {
        return Err(aurora_i18n::tr!("contents-script-script-only").into());
    }
    if !super::contents_drop::copyable(item, agent) {
        return Err(aurora_i18n::tr!("contents-script-script-no-copy").into());
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    ReadContainer,
    Next,
    Rez,
    Props,
    ReadCopy,
    AddScript,
    Rename,
    Save,
    PreserveMeta,
    RemoveOriginal,
    Delete,
    Recover,
    Done,
}

#[derive(Debug, Default)]
pub struct Report {
    pub updated: usize,
    pub already: usize,
    pub skipped: Vec<(String, Skip)>,
    pub failures: Vec<String>,
    pub stopped: Option<String>,
}

struct ExpectedUpdate {
    serial: i16,
    wanted: TaskItem,
    checked: bool,
}

pub struct Job {
    container: Uuid,
    container_key: ObjKey,
    script: InvItem,
    enabled: bool,
    pending: VecDeque<TaskItem>,
    pub stage: Stage,
    entered: Instant,
    sent: bool,
    poll_at: Instant,
    current: Option<TaskItem>,
    /// The item being rezzed, the objects before, the rez point and the last
    /// alert then.
    rezzing: Option<(TaskItem, HashSet<Uuid>, Vec3, u64)>,
    copy: Option<(Uuid, ObjKey)>,
    copy_verified: bool,
    /// The container listing before a save, its serial and the copy's name.
    snapshot: Option<(Vec<TaskItem>, i16, String)>,
    saved: Option<TaskItem>,
    saved_next: Stage,
    serial_seen: Option<(i16, Instant)>,
    contents_update: Option<ExpectedUpdate>,
    stopping: bool,
    stop_requested: bool,
    user_stopped: bool,
    name_sent: bool,
    pub inventory_error: Option<Uuid>,
    pub report: Report,
}

impl Job {
    pub fn new(container: Uuid, container_key: ObjKey, script: InvItem, enabled: bool, now: Instant) -> Self {
        Self {
            container,
            container_key,
            script,
            enabled,
            pending: VecDeque::new(),
            stage: Stage::ReadContainer,
            entered: now,
            sent: false,
            poll_at: now,
            current: None,
            rezzing: None,
            copy: None,
            copy_verified: false,
            snapshot: None,
            saved: None,
            saved_next: Stage::Delete,
            serial_seen: None,
            contents_update: None,
            stopping: false,
            stop_requested: false,
            user_stopped: false,
            name_sent: false,
            inventory_error: None,
            report: Report::default(),
        }
    }

    pub fn done(&self) -> bool {
        self.stage == Stage::Done
    }

    pub fn request_stop(&mut self) {
        self.stop_requested = true;
    }

    pub fn stop_requested(&self) -> bool {
        self.stop_requested
    }

    pub fn rez_in_flight(&self) -> bool {
        self.stage == Stage::Rez && self.sent
    }

    pub fn objects(&self) -> Vec<Uuid> {
        let mut ids = vec![self.container];
        if let Some((id, _)) = self.copy {
            ids.push(id);
        }
        ids
    }

    fn name(&self) -> String {
        self.current.as_ref().map(|i| i.name.clone()).unwrap_or_default()
    }

    pub fn status(&self) -> String {
        let name = self.name();
        match self.stage {
            Stage::ReadContainer | Stage::Next => aurora_i18n::tr!("contents-script-reading").into(),
            Stage::Rez | Stage::Props => {
                aurora_i18n::tr!("contents-script-rezzing", name = name.as_str())
            }
            Stage::ReadCopy | Stage::AddScript | Stage::Rename => {
                aurora_i18n::tr!("contents-script-adding", name = name.as_str())
            }
            Stage::Save | Stage::PreserveMeta | Stage::RemoveOriginal => {
                aurora_i18n::tr!("contents-script-saving", name = name.as_str())
            }
            Stage::Delete | Stage::Recover => {
                aurora_i18n::tr!("contents-script-cleaning", name = name.as_str())
            }
            Stage::Done => self.report_text(false),
        }
    }

    pub fn report_text(&self, details: bool) -> String {
        let r = &self.report;
        let mut text = aurora_i18n::tr!(
            "contents-script-finished",
            updated = r.updated,
            already = r.already,
            skipped = r.skipped.len()
        );
        if details && !r.skipped.is_empty() {
            let sep = aurora_i18n::tr!("content-perms-nested-separator");
            let list: Vec<String> = r
                .skipped
                .iter()
                .take(6)
                .map(|(name, why)| {
                    let label = why.label();
                    aurora_i18n::tr!("content-perms-nested-entry", name = name.as_str(), reason = label.as_str())
                })
                .collect();
            text.push(' ');
            text.push_str(&list.join(sep));
        }
        for failure in r.failures.iter().take(4) {
            text.push(' ');
            text.push_str(failure);
        }
        if let Some(stopped) = &r.stopped {
            text.push(' ');
            text.push_str(stopped);
        }
        text
    }

    fn advance(&mut self, stage: Stage, now: Instant) {
        log::info!("contents script: {:?} -> {stage:?}", self.stage);
        self.stage = stage;
        self.entered = now;
        self.sent = false;
        self.name_sent = false;
        self.poll_at = now;
    }

    fn poll(&mut self, now: Instant) -> bool {
        if now.saturating_duration_since(self.poll_at) >= POLL {
            self.poll_at = now;
            true
        } else {
            false
        }
    }

    fn listing(tool: &BuildTool, object: Uuid) -> Option<&TaskInventory> {
        tool.contents
            .objects
            .get(&object)
            .filter(|inv| !inv.loading && inv.requested.is_some())
    }

    fn read(tool: &mut BuildTool, world: &World, object: Uuid, first: bool) -> Result<bool, Failure> {
        let Some(idx) = world.objects.index_of_uuid(&object) else {
            return Err(Failure::Step(aurora_i18n::tr!("content-perms-nested-gone").into()));
        };
        if first {
            tool.contents_changed(object);
            tool.request_contents(world, idx, true);
            return Ok(false);
        }
        if Self::listing(tool, object).is_some() {
            return Ok(true);
        }
        tool.request_contents(world, idx, true);
        Ok(false)
    }

    fn rez_point(world: &World, object: Uuid) -> Option<Vec3> {
        let idx = world.objects.index_of_uuid(&object)?;
        let (position, rotation) = super::replace::region_transform(world, idx)?;
        let scale = world.objects.get(idx)?.scale;
        Some(deep_perms::rez_point(position, rotation, scale))
    }

    fn preflight(world: &World, key: ObjKey, at: Vec3) -> Result<(), Failure> {
        match world.build_right_at(key.region, at, None) {
            crate::world::land::BuildRight::Denied => {
                return Err(Failure::Preflight(aurora_i18n::tr!("content-perms-nested-land-denied").into()));
            }
            crate::world::land::BuildRight::Unknown => {}
            crate::world::land::BuildRight::Allowed => {}
        }
        if let Some(p) = world.known_parcel_at(key.region, at, None)
            && p.max_prims > 0
            && p.max_prims - p.total_prims <= 0
        {
            return Err(Failure::Preflight(aurora_i18n::tr!("content-perms-nested-parcel-full").into()));
        }
        if !world.rlva_can_rez(None) {
            return Err(Failure::Preflight(aurora_i18n::tr!("content-perms-nested-rlva").into()));
        }
        Ok(())
    }

    fn script_matches(&self, item: &TaskItem) -> bool {
        item.asset_type == AT_LSL_TEXT
            && !item.is_folder
            && ((!self.script.asset_id.is_nil() && item.asset_id == self.script.asset_id) || item.name == self.script.name)
    }

    fn script_task_item(&self, object: Uuid) -> TaskItem {
        let mut item = super::task_inventory::from_inventory(object, &self.script);
        item.creation_date = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(item.creation_date, |d| d.as_secs() as i32);
        item
    }

    fn tick(&mut self, tool: &mut BuildTool, world: &World, now: Instant) {
        if self.stage == Stage::Done {
            return;
        }
        if self.stop_requested && !self.user_stopped {
            self.user_stopped = true;
            self.stopping = true;
            log::info!("contents script: stop asked at {:?}", self.stage);
            if self.report.stopped.is_none() {
                self.report.stopped = Some(aurora_i18n::tr!("content-perms-nested-stopped").into());
            }
            if !self.rez_in_flight()
                && !matches!(
                    self.stage,
                    Stage::Props | Stage::Save | Stage::PreserveMeta | Stage::RemoveOriginal | Stage::Delete | Stage::Recover | Stage::Done
                )
            {
                let next = if self.copy.is_some() && self.copy_verified {
                    Stage::Recover
                } else {
                    Stage::Done
                };
                self.advance(next, now);
                return;
            }
        }
        let elapsed = now.saturating_duration_since(self.entered);
        match self.stage {
            Stage::Rename if elapsed > NAME_WAIT => {
                log::warn!("contents script: the name of {} not confirmed, saving anyway", self.name());
                self.advance(Stage::Save, now);
                return;
            }
            Stage::RemoveOriginal if elapsed > TIMEOUT => {
                let name = self.name();
                self.report
                    .failures
                    .push(aurora_i18n::tr!("content-perms-nested-original-kept", name = name.as_str()));
                self.advance(Stage::Delete, now);
                return;
            }
            Stage::Delete | Stage::Recover if elapsed > TIMEOUT => {
                let name = self.name();
                self.report
                    .failures
                    .push(aurora_i18n::tr!("content-perms-nested-copy-left", name = name.as_str()));
                self.copy = None;
                let next = self.after_item(tool, world);
                self.advance(next, now);
                return;
            }
            Stage::Rez if elapsed > ARRIVAL => {
                self.fail(tool, world, Failure::RezTimeout, now);
                return;
            }
            Stage::Props if elapsed > TIMEOUT => {
                self.fail(tool, world, Failure::Unverified, now);
                return;
            }
            Stage::Save if elapsed > TIMEOUT => {
                let gone = self
                    .current
                    .as_ref()
                    .and_then(|original| {
                        Self::listing(tool, self.container).map(|inv| !inv.items.iter().any(|i| i.item_id == original.item_id))
                    })
                    .unwrap_or(false);
                let failure = if gone {
                    Failure::OriginalGone
                } else {
                    Failure::Step(aurora_i18n::tr!("content-perms-nested-save-unconfirmed").into())
                };
                self.fail(tool, world, failure, now);
                return;
            }
            Stage::Next | Stage::Done => {}
            _ if elapsed > TIMEOUT => {
                self.fail(
                    tool,
                    world,
                    Failure::Step(aurora_i18n::tr!("content-perms-nested-timeout").into()),
                    now,
                );
                return;
            }
            _ => {}
        }
        match self.step(tool, world, now) {
            Ok(Some(next)) => self.advance(next, now),
            Ok(None) => {}
            Err(failure) => self.fail(tool, world, failure, now),
        }
    }

    fn after_item(&mut self, tool: &BuildTool, world: &World) -> Stage {
        if self.stopping { Stage::Done } else { self.next_item(tool, world) }
    }

    fn next_item(&mut self, tool: &BuildTool, world: &World) -> Stage {
        if let Some(item) = self.pending.pop_front() {
            let Some(idx) = world.objects.index_of_uuid(&self.container) else {
                self.report.failures.push(aurora_i18n::tr!("content-perms-nested-gone").into());
                return Stage::Done;
            };
            if !tool.contents_editable(world, idx) {
                self.report.failures.push(aurora_i18n::tr!("content-perms-nested-gone").into());
                return Stage::Done;
            }
            self.current = Some(item);
            self.copy = None;
            self.copy_verified = false;
            self.rezzing = None;
            self.snapshot = None;
            self.saved = None;
            self.serial_seen = None;
            self.contents_update = None;
            return Stage::Rez;
        }
        log::info!(
            "contents script: finished, {} updated, {} already had it, {} skipped, {} failures",
            self.report.updated,
            self.report.already,
            self.report.skipped.len(),
            self.report.failures.len()
        );
        Stage::Done
    }

    fn fail(&mut self, tool: &mut BuildTool, world: &World, failure: Failure, now: Instant) {
        let rec = deep_perms::recovery(&failure);
        let name = self.name();
        let reason = match &failure {
            Failure::Preflight(text) => text.clone(),
            Failure::RezRefused(alert) => {
                aurora_i18n::tr!("content-perms-nested-rez-refused", name = name.as_str(), reason = alert.as_str())
            }
            Failure::RezTimeout => aurora_i18n::tr!("content-perms-nested-rez-timeout", name = name.as_str()),
            Failure::NotOurs => aurora_i18n::tr!("content-perms-nested-not-ours", name = name.as_str()),
            Failure::Unverified => aurora_i18n::tr!("content-perms-nested-unverified", name = name.as_str()),
            Failure::GroupSplit => aurora_i18n::tr!("content-perms-nested-group-split", name = name.as_str()),
            Failure::Step(text) => aurora_i18n::tr!("content-perms-nested-failed", name = name.as_str(), reason = text.as_str()),
            Failure::OriginalGone => aurora_i18n::tr!("content-perms-nested-original-gone", name = name.as_str()),
        };
        log::warn!("contents script: {failure:?} at {:?}: {reason}", self.stage);
        self.rezzing = None;
        self.saved = None;
        self.snapshot = None;
        self.contents_update = None;
        if rec.stop {
            self.stopping = true;
            if self.report.stopped.is_none() {
                self.report.stopped = Some(reason);
            } else {
                self.report.failures.push(reason);
            }
        } else {
            self.report.failures.push(reason);
        }
        let next = if rec.delete_copy && self.copy.is_some() && self.copy_verified {
            Stage::Recover
        } else {
            self.copy = None;
            if self.stopping { Stage::Done } else { self.next_item(tool, world) }
        };
        self.advance(next, now);
    }

    fn step(&mut self, tool: &mut BuildTool, world: &World, now: Instant) -> Result<Option<Stage>, Failure> {
        let first = !self.sent;
        self.sent = true;
        if let Some(errored) = self.inventory_error.take() {
            let is_container = errored == self.container;
            let is_copy = self.copy.is_some_and(|(id, _)| id == errored);
            if is_container || is_copy {
                return Err(Failure::Step(aurora_i18n::tr!("content-perms-nested-unreadable").into()));
            }
        }
        let container_key = self.container_key;
        let container = self.container;
        match self.stage {
            Stage::ReadContainer => {
                if !Self::read(tool, world, container, first)? {
                    return Ok(None);
                }
                let items: Vec<TaskItem> = Self::listing(tool, container)
                    .map(|inv| inv.items.iter().filter(|i| !i.is_folder).cloned().collect())
                    .unwrap_or_default();
                let (eligible, skipped) = scan(&items, world.agent_id, world.groups.active);
                self.report.skipped.extend(skipped);
                self.pending = eligible.into();
                if self.pending.is_empty() {
                    return Ok(Some(Stage::Done));
                }
                let at =
                    Self::rez_point(world, container).ok_or_else(|| Failure::Step(aurora_i18n::tr!("content-perms-nested-gone").into()))?;
                Self::preflight(world, container_key, at)?;
                Ok(Some(Stage::Next))
            }
            Stage::Next => {
                self.current = None;
                Ok(Some(self.next_item(tool, world)))
            }
            Stage::Rez => {
                if first {
                    let Some(original) = self.current.clone() else {
                        return Ok(Some(Stage::Done));
                    };
                    let at = Self::rez_point(world, container)
                        .ok_or_else(|| Failure::Step(aurora_i18n::tr!("content-perms-nested-gone").into()))?;
                    let inv = original
                        .to_inv_item()
                        .ok_or_else(|| Failure::Step(aurora_i18n::tr!("content-perms-nested-gone").into()))?;
                    let before: HashSet<Uuid> = world.objects.iter().map(|(_, o)| o.full_id).collect();
                    let alert = world.recent_alerts.back().map_or(0, |a| a.0);
                    log::info!("contents script: rezzing {} from {container}", original.name);
                    tool.send(BuildCmd::RezInventory(Box::new(aurora_net::inventory::rez::RezInventory {
                        handle: container_key.region,
                        group: world.group_for_rez(true),
                        ray_start: at,
                        ray_end: at,
                        target: Uuid::nil(),
                        selected: true,
                        remove: task_agent_mask(&original, world.agent_id) & perm::COPY == 0,
                        source_folder: inv.parent,
                        from_task: container,
                        notecard: None,
                        item: inv,
                    })));
                    self.rezzing = Some((original, before, at, alert));
                    return Ok(None);
                }
                let Some((item, before, at, alert)) = self.rezzing.clone() else {
                    return Ok(Some(Stage::Next));
                };
                let seen = world.objects.iter().map(|(_, o)| deep_perms::Seen {
                    id: o.full_id,
                    root: o.parent_id == 0,
                    avatar: o.is_avatar(),
                    flags: o.update_flags,
                    position: o.position,
                    scale: o.scale,
                });
                if let Some(id) = deep_perms::arrival(seen, &before, at) {
                    let Some(o) = world.objects.index_of_uuid(&id).and_then(|i| world.objects.get(i)) else {
                        return Ok(None);
                    };
                    log::info!("contents script: {} arrived as {id}, checking origin", item.name);
                    self.copy = Some((id, o.key));
                    self.copy_verified = false;
                    self.rezzing = None;
                    return Ok(Some(Stage::Props));
                }
                if let Some((_, message)) = world
                    .recent_alerts
                    .iter()
                    .find(|(n, text)| *n > alert && deep_perms::rez_refusal(text, &item.name))
                {
                    return Err(Failure::RezRefused(message.clone()));
                }
                Ok(None)
            }
            Stage::Props => {
                let Some((id, key)) = self.copy else {
                    return Ok(Some(Stage::Next));
                };
                if first {
                    tool.props.remove(&id);
                }
                if first || self.poll(now) {
                    tool.send(BuildCmd::Select {
                        handle: key.region,
                        local_ids: vec![key.local_id],
                    });
                }
                let Some(props) = tool.props.get(&id).filter(|p| p.full).cloned() else {
                    return Ok(None);
                };
                if props.from_task_id != container {
                    return Err(Failure::NotOurs);
                }
                self.copy_verified = true;
                if props.owner_id != world.agent_id || props.owner_mask & perm::MODIFY == 0 {
                    return Err(Failure::Step(aurora_i18n::tr!("content-perms-nested-skip-no-modify").into()));
                }
                if self.user_stopped {
                    return Ok(Some(Stage::Recover));
                }
                Ok(Some(Stage::ReadCopy))
            }
            Stage::ReadCopy => {
                let Some((id, _)) = self.copy else {
                    return Ok(Some(Stage::Next));
                };
                if !Self::read(tool, world, id, first)? {
                    return Ok(None);
                }
                let already = Self::listing(tool, id)
                    .map(|inv| inv.items.iter().any(|i| self.script_matches(i)))
                    .unwrap_or(false);
                if already {
                    self.report.already += 1;
                    return Ok(Some(Stage::Delete));
                }
                Ok(Some(Stage::AddScript))
            }
            Stage::AddScript => {
                let Some((id, key)) = self.copy else {
                    return Ok(Some(Stage::Next));
                };
                if first {
                    let item = self.script_task_item(id);
                    log::info!("contents script: adding {} to {} ({id})", self.script.name, self.name());
                    tool.send(BuildCmd::RezScript {
                        handle: key.region,
                        local_id: key.local_id,
                        enabled: self.enabled,
                        group_id: world.groups.active,
                        item: Box::new(item),
                    });
                    tool.contents_changed(id);
                }
                if !Self::read(tool, world, id, false)? {
                    return Ok(None);
                }
                let present = Self::listing(tool, id)
                    .map(|inv| inv.items.iter().any(|i| self.script_matches(i)))
                    .unwrap_or(false);
                if !present {
                    // The listing can predate the simulator applying RezScript
                    // (the request and the uploaded task update race). Ask
                    // again until the script appears in the listing.
                    if self.poll(now) {
                        tool.contents_changed(id);
                        if let Some(idx) = world.objects.index_of_uuid(&id) {
                            tool.request_contents(world, idx, true);
                        }
                    }
                    return Ok(None);
                }
                tool.props.remove(&id);
                Ok(Some(Stage::Rename))
            }
            Stage::Rename => {
                let Some((id, key)) = self.copy else {
                    return Ok(Some(Stage::Save));
                };
                let Some(original) = self.current.clone() else {
                    return Ok(Some(Stage::Save));
                };
                if first {
                    tool.props.remove(&id);
                }
                if first || self.poll(now) {
                    tool.send(BuildCmd::Select {
                        handle: key.region,
                        local_ids: vec![key.local_id],
                    });
                }
                let Some(props) = tool.props.get(&id).filter(|p| p.full) else {
                    return Ok(None);
                };
                if props.name == original.name {
                    return Ok(Some(Stage::Save));
                }
                if !self.name_sent {
                    self.name_sent = true;
                    log::info!("contents script: renaming copy {:?} back to {:?}", props.name, original.name);
                    tool.send(BuildCmd::SetName {
                        handle: key.region,
                        local_ids: vec![key.local_id],
                        name: original.name.clone(),
                    });
                    tool.send(BuildCmd::Select {
                        handle: key.region,
                        local_ids: vec![key.local_id],
                    });
                }
                Ok(None)
            }
            Stage::Save => {
                let Some(original) = self.current.clone() else {
                    return Ok(Some(Stage::Delete));
                };
                if world.objects.index_of_uuid(&container).is_none() {
                    return Err(Failure::Step(aurora_i18n::tr!("content-perms-nested-gone").into()));
                }
                if first {
                    self.snapshot = None;
                    self.saved = None;
                    self.serial_seen = None;
                    Self::read(tool, world, container, true)?;
                    return Ok(None);
                }
                if self.snapshot.is_none() {
                    let Some(inv) = Self::listing(tool, container) else {
                        Self::read(tool, world, container, false)?;
                        return Ok(None);
                    };
                    if tool
                        .props
                        .get(&container)
                        .filter(|p| p.full)
                        .is_some_and(|p| deep_perms::serial_moves(p.inventory_serial, inv.serial).is_none())
                    {
                        if self.poll(now) {
                            Self::read(tool, world, container, true)?;
                        }
                        return Ok(None);
                    }
                    let before: Vec<TaskItem> = inv.items.iter().filter(|i| !i.is_folder).cloned().collect();
                    if !before.iter().any(|i| i.item_id == original.item_id) {
                        return Err(Failure::OriginalGone);
                    }
                    let saved_as = self
                        .copy
                        .and_then(|(id, _)| tool.props.get(&id).filter(|p| p.full))
                        .map_or_else(|| original.name.clone(), |p| p.name.clone());
                    let serial = inv.serial;
                    self.snapshot = Some((before, serial, saved_as));
                    self.serial_seen = None;
                    let Some((_, key)) = self.copy else {
                        return Err(Failure::Step(aurora_i18n::tr!("content-perms-nested-gone").into()));
                    };
                    log::info!("contents script: saving {} back into {container}", original.name);
                    tool.send(BuildCmd::DeRez {
                        handle: key.region,
                        local_ids: vec![key.local_id],
                        destination: derez::SAVE_INTO_TASK_INVENTORY,
                        destination_id: container,
                        group_id: world.groups.active,
                    });
                    Self::read(tool, world, container, true)?;
                    return Ok(None);
                }
                let Some(inv) = Self::listing(tool, container) else {
                    Self::read(tool, world, container, false)?;
                    return Ok(None);
                };
                let Some((before, serial, saved_as)) = self.snapshot.clone() else {
                    return Ok(Some(Stage::Delete));
                };
                let moves = deep_perms::serial_moves(serial, inv.serial).filter(|_| {
                    self.serial_seen
                        .is_none_or(|(seen, _)| deep_perms::serial_moves(seen, inv.serial).is_some())
                });
                let Some(moves) = moves else {
                    if self.poll(now) {
                        Self::read(tool, world, container, true)?;
                    }
                    return Ok(None);
                };
                let items: Vec<TaskItem> = inv.items.iter().filter(|i| !i.is_folder).cloned().collect();
                if self.serial_seen.is_none_or(|(seen, _)| seen != inv.serial) {
                    self.serial_seen = Some((inv.serial, now));
                }
                let quiet = self
                    .serial_seen
                    .is_some_and(|(_, since)| now.saturating_duration_since(since) >= SERIAL_QUIET);
                let outcome = deep_perms::save_outcome(&before, &items, &original, &saved_as, moves, quiet);
                let (saved, next) = match outcome {
                    Saved::Pending => {
                        if self.poll(now) {
                            Self::read(tool, world, container, true)?;
                        }
                        return Ok(None);
                    }
                    Saved::Added(new) => (new, Stage::RemoveOriginal),
                    Saved::Replaced(new) => (new, Stage::Delete),
                    Saved::InPlace => {
                        let Some(item) = items.into_iter().find(|i| i.item_id == original.item_id) else {
                            return Err(Failure::OriginalGone);
                        };
                        (item, Stage::Delete)
                    }
                    Saved::Unnamed(new) => {
                        self.report
                            .failures
                            .push(aurora_i18n::tr!("contents-script-saved-unnamed", name = original.name.as_str()));
                        (new, Stage::Delete)
                    }
                };
                self.saved = Some(saved);
                self.saved_next = next;
                Ok(Some(Stage::PreserveMeta))
            }
            Stage::PreserveMeta => {
                let (Some(original), Some(saved)) = (self.current.clone(), self.saved.clone()) else {
                    return Err(Failure::Step(aurora_i18n::tr!("content-perms-nested-unreadable").into()));
                };
                if first {
                    let mut wanted = original.clone();
                    wanted.item_id = saved.item_id;
                    wanted.parent_id = container;
                    wanted.asset_id = saved.asset_id;
                    wanted.creation_date = saved.creation_date;
                    if !world
                        .objects
                        .index_of_uuid(&container)
                        .is_some_and(|idx| tool.contents_editable(world, idx))
                    {
                        return Err(Failure::Step(aurora_i18n::tr!("content-perms-nested-gone").into()));
                    }
                    let Some(inv) = Self::listing(tool, container) else {
                        return Err(Failure::Step(aurora_i18n::tr!("content-perms-nested-unreadable").into()));
                    };
                    let serial = inv.serial;
                    tool.send(BuildCmd::UpdateTaskInventory {
                        handle: container_key.region,
                        local_id: container_key.local_id,
                        item: Box::new(wanted.clone()),
                    });
                    self.contents_update = Some(ExpectedUpdate {
                        serial,
                        wanted,
                        checked: false,
                    });
                    Self::read(tool, world, container, true)?;
                    return Ok(None);
                }
                if self.confirm_update(tool, world, container, now)?.is_none() {
                    return Ok(None);
                }
                self.contents_update = None;
                self.report.updated += 1;
                Ok(Some(self.saved_next))
            }
            Stage::RemoveOriginal => {
                let (Some(original), Some(_)) = (self.current.clone(), self.saved.as_ref()) else {
                    return Ok(Some(Stage::Delete));
                };
                if first {
                    tool.send(BuildCmd::RemoveTaskInventory {
                        handle: container_key.region,
                        local_id: container_key.local_id,
                        item_id: original.item_id,
                    });
                    Self::read(tool, world, container, true)?;
                    return Ok(None);
                }
                let Some(inv) = Self::listing(tool, container) else {
                    Self::read(tool, world, container, false)?;
                    return Ok(None);
                };
                if inv.items.iter().any(|i| i.item_id == original.item_id) {
                    if self.poll(now) {
                        Self::read(tool, world, container, true)?;
                    }
                    return Ok(None);
                }
                Ok(Some(Stage::Delete))
            }
            Stage::Delete | Stage::Recover => {
                let Some((id, key)) = self.copy else {
                    return Ok(Some(self.after_item(tool, world)));
                };
                if !self.copy_verified {
                    // never delete an object whose origin was not checked
                    self.copy = None;
                    self.saved = None;
                    return Ok(Some(self.after_item(tool, world)));
                }
                self.saved = None;
                if first {
                    if world.objects.index_of_uuid(&id).is_some() {
                        log::info!("contents script: deleting the copy {id}");
                        tool.send(BuildCmd::DeRez {
                            handle: key.region,
                            local_ids: vec![key.local_id],
                            destination: derez::TRASH,
                            destination_id: BuildTool::folder_of_type(world, TRASH_FOLDER),
                            group_id: world.groups.active,
                        });
                    } else {
                        self.copy = None;
                        return Ok(Some(self.after_item(tool, world)));
                    }
                    return Ok(None);
                }
                if world.objects.index_of_uuid(&id).is_some() {
                    return Ok(None);
                }
                self.copy = None;
                Ok(Some(self.after_item(tool, world)))
            }
            Stage::Done => Ok(None),
        }
    }

    /// Ask for a fresh container listing after a contents write and confirm
    /// the item came back with the original metadata.
    fn confirm_update(&mut self, tool: &mut BuildTool, world: &World, object: Uuid, now: Instant) -> Result<Option<i16>, Failure> {
        if self.contents_update.as_ref().is_some_and(|u| u.checked) {
            if self.poll(now) {
                if let Some(u) = self.contents_update.as_mut() {
                    u.checked = false;
                }
                Self::read(tool, world, object, true)?;
            }
            return Ok(None);
        }
        let Some(inv) = Self::listing(tool, object) else {
            Self::read(tool, world, object, false)?;
            return Ok(None);
        };
        let Some(update) = self.contents_update.as_mut() else {
            return Err(Failure::Step(aurora_i18n::tr!("content-perms-nested-unreadable").into()));
        };
        update.checked = true;
        if deep_perms::serial_moves(update.serial, inv.serial).is_none() {
            return Ok(None);
        }
        update.serial = inv.serial;
        let actual = inv.items.iter().find(|i| i.item_id == update.wanted.item_id);
        let matches = actual.is_some_and(|actual| metadata_matches(&update.wanted, actual));
        Ok(matches.then_some(inv.serial))
    }
}

fn metadata_matches(wanted: &TaskItem, actual: &TaskItem) -> bool {
    actual.name == wanted.name
        && actual.description == wanted.description
        && actual.base_mask == wanted.base_mask
        && actual.owner_mask == wanted.owner_mask
        && actual.group_mask == wanted.group_mask
        && actual.everyone_mask == wanted.everyone_mask
        && actual.next_owner_mask == wanted.next_owner_mask
        && actual.flags == wanted.flags
        && actual.asset_type == wanted.asset_type
        && actual.inv_type == wanted.inv_type
}

impl BuildTool {
    pub(crate) fn contents_script_inventory_error(&mut self, object: Uuid) {
        if let Some(job) = self.ui.contents_script.job.as_mut() {
            job.inventory_error = Some(object);
        }
    }

    /// Start inserting `script` into the object items in `container`'s
    /// contents. Returns an error shown in the window when the target is not
    /// usable.
    pub fn start_contents_script(&mut self, world: &World, script: &InvItem, enabled: bool) -> Result<(), String> {
        if self.ui.contents_script.job.is_some() {
            return Err(aurora_i18n::tr!("contents-script-busy").into());
        }
        let Some(idx) = self.contents_target(world) else {
            return Err(aurora_i18n::tr!("contents-script-no-container").into());
        };
        if self.sel_prims(world).len() != 1 {
            return Err(aurora_i18n::tr!("contents-script-one-object").into());
        }
        if !self.contents_editable(world, idx) {
            return Err(aurora_i18n::tr!("contents-script-container-not-editable").into());
        }
        script_usable(script, world.agent_id)?;
        if super::contents_drop::accepts(world, idx, script).is_err() {
            return Err(aurora_i18n::tr!("contents-script-not-accepted").into());
        }
        let Some(o) = world.objects.get(idx) else {
            return Err(aurora_i18n::tr!("contents-script-no-container").into());
        };
        let job = Job::new(o.full_id, o.key, script.clone(), enabled, Instant::now());
        log::info!("contents script: started for container {} with script {}", o.full_id, script.name);
        self.contents_changed(o.full_id);
        self.request_contents(world, idx, true);
        self.ui.contents_script.job = Some(job);
        Ok(())
    }

    pub(crate) fn advance_contents_script(&mut self, world: &World, now: Instant) {
        let Some(mut job) = self.ui.contents_script.job.take() else {
            return;
        };
        job.tick(self, world, now);
        if job.done() {
            let text = job.report_text(true);
            log::info!("contents script: {text}");
            self.ui.contents_script.status = job.report_text(false);
            self.status = text;
        } else {
            self.ui.contents_script.status = job.status();
            self.ui.contents_script.job = Some(job);
        }
    }
}
