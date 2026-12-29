//! "Insert script into objects": the rules, then whole jobs against the demo
//! simulator.

use super::*;
use crate::build::demo_sim::DemoSim;
use crate::build::{BuildSettings, Tool};
use crate::world::inventory::Inventory;
use aurora_net::build::{TaskItem, perm};
use aurora_net::{NetCommand, NetEvent};
use std::sync::Arc;

const ALL: u32 = 0x7fff_ffff;
const AGENT: Uuid = Uuid::from_u128(1);
const GROUP: Uuid = Uuid::from_u128(2);

fn object(owner: Uuid, owner_mask: u32) -> TaskItem {
    TaskItem {
        item_id: Uuid::from_u128(10),
        owner_id: owner,
        asset_type: 6,
        inv_type: 6,
        base_mask: ALL,
        owner_mask,
        name: "Box".into(),
        ..Default::default()
    }
}

fn script(agent: Uuid) -> InvItem {
    InvItem {
        id: Uuid::from_u128(100),
        parent: Uuid::from_u128(1),
        name: "Script".into(),
        asset_type: 10,
        inv_type: 10,
        asset_id: Uuid::from_u128(200),
        owner: agent,
        base_mask: ALL,
        owner_mask: perm::COPY | perm::MODIFY | perm::TRANSFER,
        ..Default::default()
    }
}

#[test]
fn eligibility_follows_the_rez_and_modify_rules() {
    assert_eq!(eligibility(&object(AGENT, ALL), AGENT, GROUP), Ok(()));
    assert_eq!(eligibility(&object(AGENT, ALL & !perm::COPY), AGENT, GROUP), Err(Skip::NoCopy));
    assert_eq!(eligibility(&object(AGENT, ALL & !perm::TRANSFER), AGENT, GROUP), Err(Skip::NoCopy));
    assert_eq!(eligibility(&object(AGENT, ALL & !perm::MODIFY), AGENT, GROUP), Err(Skip::NoModify));
    let mut coalesced = object(AGENT, ALL);
    coalesced.flags = crate::ui::inventory::OBJECT_HAS_MULTIPLE_ITEMS;
    assert_eq!(eligibility(&coalesced, AGENT, GROUP), Err(Skip::Coalesced));
}

#[test]
fn scan_lists_only_object_items() {
    let mut note = object(AGENT, ALL);
    note.asset_type = 7;
    let mut folder = object(AGENT, ALL);
    folder.is_folder = true;
    let mut sealed = object(AGENT, ALL & !perm::COPY);
    sealed.name = "Sealed".into();
    let (eligible, skipped) = scan(&[note, folder, object(AGENT, ALL), sealed], AGENT, GROUP);
    assert_eq!(eligible.len(), 1);
    assert_eq!(skipped, vec![("Sealed".to_owned(), Skip::NoCopy)]);
}

#[test]
fn script_must_be_a_copyable_script_even_with_a_hidden_asset() {
    let item = script(AGENT);
    assert_eq!(script_usable(&item, AGENT), Ok(()));
    let mut hidden = script(AGENT);
    hidden.asset_id = Uuid::nil();
    assert_eq!(script_usable(&hidden, AGENT), Ok(()), "inventory scripts can hide their asset UUID");
    let mut item = script(AGENT);
    item.asset_type = 6;
    assert!(script_usable(&item, AGENT).is_err());
    let mut item = script(AGENT);
    item.owner_mask &= !perm::COPY;
    assert!(script_usable(&item, AGENT).is_err());
    let mut item = script(AGENT);
    item.group_owned = true;
    assert!(script_usable(&item, AGENT).is_err());
}

#[test]
fn ui_candidates_list_inventory_scripts_with_paths() {
    let mut inv = Inventory {
        root: Uuid::from_u128(1),
        ..Default::default()
    };
    inv.items.insert(
        Uuid::from_u128(100),
        InvItem {
            id: Uuid::from_u128(100),
            parent: Uuid::from_u128(1),
            name: "Script".into(),
            asset_type: 10,
            inv_type: 10,
            ..Default::default()
        },
    );
    inv.items.insert(
        Uuid::from_u128(101),
        InvItem {
            id: Uuid::from_u128(101),
            parent: Uuid::from_u128(1),
            name: "Object".into(),
            asset_type: 6,
            inv_type: 6,
            ..Default::default()
        },
    );
    let candidates = crate::build::ui::contents_script::demo_candidates(&inv);
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].name, "Script");
}

struct Harness {
    world: World,
    tool: BuildTool,
    sim: DemoSim,
    clock: Instant,
    container: Uuid,
    sent: Vec<BuildCmd>,
    drop: Box<dyn FnMut(&BuildCmd, &World) -> bool>,
    lookalike_next: bool,
}

impl Harness {
    fn new() -> Self {
        let mut world = World::new(Arc::new(crate::scene::avatar::AvatarLibrary::load()));
        // enable the demo scenario for this test
        let handle = 1u64;
        for event in crate::demo::events() {
            world.apply(event);
        }
        // demo::events only adds the bin when AURORA_DEMO_CONTENTS_SCRIPT is set;
        // add it directly to keep the test independent of the environment.
        for event in demo::events(handle, 25.0) {
            world.apply(event);
        }
        let container = demo::id(demo::BIN);
        let mut h = Self {
            world,
            tool: BuildTool::default(),
            sim: DemoSim::default(),
            clock: Instant::now(),
            container,
            sent: Vec::new(),
            drop: Box::new(|_, _| false),
            lookalike_next: false,
        };
        let idx = h.world.objects.index_of_uuid(&container).expect("container");
        h.tool.open_build(Tool::Edit);
        h.tool.tab = 4;
        h.tool.click_select(&mut h.world, &BuildSettings::default(), Some(idx), false);
        h.pump();
        h
    }

    fn deliver(&mut self, event: NetEvent) {
        if let Some(event) = self.world.apply(event) {
            match event {
                NetEvent::ObjectProperties(props) => self.tool.on_properties(&self.world, props, std::iter::empty()),
                NetEvent::TaskInventory {
                    object,
                    serial,
                    result: Ok(items),
                } => self.tool.on_task_inventory(&self.world, object, serial, items),
                NetEvent::TaskInventory {
                    object, result: Err(e), ..
                } => self.tool.replacement_task_inventory_error(object, e),
                NetEvent::ScriptRunning {
                    object_id,
                    item_id,
                    running,
                    compile,
                } => {
                    self.tool.contents.running.insert((object_id, item_id), (running, compile));
                }
                _ => {}
            }
        }
    }

    fn pump(&mut self) {
        for _ in 0..16 {
            let commands = std::mem::take(&mut self.tool.out);
            if commands.is_empty() {
                break;
            }
            for command in commands {
                let NetCommand::Build(command) = command else { continue };
                if (self.drop)(&command, &self.world) {
                    continue;
                }
                self.sent.push(command.clone());
                if self.lookalike_next && matches!(command, BuildCmd::RezInventory(_)) {
                    self.lookalike_next = false;
                    let BuildCmd::RezInventory(rez) = &command else { unreachable!() };
                    let mut obj = crate::demo::inventory_rez(rez);
                    obj.position = rez.ray_end;
                    self.deliver(NetEvent::ObjectUpdates {
                        handle: rez.handle,
                        objects: vec![obj],
                    });
                    continue;
                }
                let events = self.sim.reply(&self.world, &command);
                for event in events {
                    self.deliver(event);
                }
            }
        }
    }

    fn script(&self) -> InvItem {
        demo::script_item(Uuid::from_u128(1), self.world.agent_id, "Demo Script")
    }

    fn start(&mut self) {
        let script = self.script();
        let result = self.tool.start_contents_script(&self.world, &script, true);
        assert_eq!(result, Ok(()));
        assert!(self.tool.ui.contents_script.job.is_some());
    }

    fn tick(&mut self) -> bool {
        self.clock += Duration::from_millis(250);
        self.tool.advance_contents_script(&self.world, self.clock);
        self.pump();
        self.tool.ui.contents_script.job.is_some()
    }

    fn run_until(&mut self, mut stop: impl FnMut(&Job) -> bool) -> String {
        self.start();
        for _ in 0..1000 {
            if let Some(job) = self.tool.ui.contents_script.job.as_mut()
                && !job.stop_requested()
                && stop(job)
            {
                job.request_stop();
            }
            if !self.tick() {
                return self.tool.ui.contents_script.status.clone();
            }
        }
        panic!("contents script never finished");
    }

    fn items(&mut self) -> Vec<TaskItem> {
        let handle = self.world.main_region.expect("region");
        let events = self.sim.reply(
            &self.world,
            &BuildCmd::RequestTaskInventory {
                handle,
                local_id: demo::BIN,
                object_id: self.container,
            },
        );
        events
            .into_iter()
            .find_map(|e| match e {
                NetEvent::TaskInventory { result: Ok(items), .. } => Some(items.into_iter().filter(|i| !i.is_folder).collect()),
                _ => None,
            })
            .expect("container listing")
    }

    fn rezzed_left(&self) -> usize {
        self.world
            .objects
            .iter()
            .filter(|(_, o)| o.update_flags & crate::build::FLAGS_CREATE_SELECTED != 0)
            .count()
    }
}

#[test]
fn job_adds_the_script_to_every_eligible_object() {
    let mut h = Harness::new();
    let status = h.run_until(|_| false);
    assert!(status.contains("2 updated"), "{status}");
    assert_eq!(h.rezzed_left(), 0);

    let items = h.items();
    assert_eq!(items.len(), 3);
    for item in &items {
        if item.name == aurora_i18n::tr!("contents-script-demo-sealed") {
            assert!(!h.sim.stored(item.item_id).is_some_and(|s| s.iter().any(|i| i.asset_type == 10)));
        } else {
            let stored = h.sim.stored(item.item_id).expect("stored contents");
            assert!(stored.iter().any(|i| i.asset_type == 10 && i.name == "Demo Script"), "{stored:?}");
            assert_eq!(item.owner_mask, ALL);
            assert_eq!(item.next_owner_mask, perm::MOVE | perm::TRANSFER | perm::COPY | perm::MODIFY);
        }
    }
}

#[test]
fn a_second_run_skips_objects_already_holding_the_script() {
    let mut h = Harness::new();
    h.run_until(|_| false);
    let status = h.run_until(|_| false);
    assert!(status.contains("0 updated"), "{status}");
    assert!(status.contains("2 already"), "{status}");
    assert_eq!(h.rezzed_left(), 0);
}

#[test]
fn stop_deletes_the_copy_and_leaves_the_original() {
    let mut h = Harness::new();
    let before = h.items().len();
    let status = h.run_until(|job| job.stage == Stage::AddScript);
    assert!(
        status.contains(&aurora_i18n::tr!("content-perms-nested-stopped").to_string()),
        "{status}"
    );
    assert_eq!(h.rezzed_left(), 0);
    let items = h.items();
    assert_eq!(items.len(), before);
    assert!(
        items
            .iter()
            .all(|i| !h.sim.stored(i.item_id).is_some_and(|s| s.iter().any(|x| x.asset_type == 10)))
    );
}

#[test]
fn an_unverified_arrival_is_not_deleted() {
    let mut h = Harness::new();
    h.lookalike_next = true;
    let status = h.run_until(|_| false);
    assert!(
        status.contains(&aurora_i18n::tr!("content-perms-nested-not-ours", name = "Alpha Box").to_string()),
        "{status}"
    );
    assert_eq!(h.rezzed_left(), 1, "the other object is left alone");
}

#[test]
fn a_rez_refusal_stops_before_any_save() {
    let mut h = Harness::new();
    h.sim.deep_refuse = true;
    let before = h.items().len();
    let status = h.run_until(|_| false);
    assert!(
        status.contains(&aurora_i18n::tr!("contents-script-demo-alpha").to_string()),
        "{status}"
    );
    assert_eq!(h.rezzed_left(), 0);
    assert_eq!(h.items().len(), before);
}

#[test]
fn a_save_that_replaces_the_original_in_place_keeps_one_scripted_item() {
    let mut h = Harness::new();
    h.sim.deep_in_place = true;
    let status = h.run_until(|_| false);
    assert!(status.contains("2 updated"), "{status}");
    assert_eq!(h.rezzed_left(), 0);
    let items = h.items();
    assert_eq!(items.len(), 3);
    let scripted: Vec<_> = items
        .iter()
        .filter(|i| h.sim.stored(i.item_id).is_some_and(|s| s.iter().any(|x| x.asset_type == 10)))
        .collect();
    assert_eq!(scripted.len(), 2);
}

#[test]
fn a_script_with_a_hidden_asset_uuid_is_still_added_and_matched_by_name() {
    let mut h = Harness::new();
    let mut script = h.script();
    script.asset_id = Uuid::nil();
    let result = h.tool.start_contents_script(&h.world, &script, true);
    assert_eq!(result, Ok(()));
    for _ in 0..1000 {
        if !h.tick() {
            break;
        }
    }
    let status = h.tool.ui.contents_script.status.clone();
    assert!(status.contains("2 updated"), "{status}");
    assert_eq!(h.rezzed_left(), 0);
    let items = h.items();
    for item in &items {
        if item.name != aurora_i18n::tr!("contents-script-demo-sealed") {
            let stored = h.sim.stored(item.item_id).expect("stored contents");
            assert!(stored.iter().any(|i| i.asset_type == 10 && i.name == "Demo Script"), "{stored:?}");
        }
    }
}
