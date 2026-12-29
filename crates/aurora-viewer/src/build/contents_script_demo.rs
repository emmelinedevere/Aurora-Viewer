//! `AURORA_DEMO_CONTENTS_SCRIPT`: a bin near the avatar whose contents hold
//! plain object items, for "Insert script into objects"
//! (`build/contents_script.rs`). `1` opens the window for the selected bin;
//! `run` also picks the demo script and starts the job once the contents
//! and inventory are loaded.

use aurora_net::build::{TaskItem, perm};
use aurora_net::{NetEvent, objects::ObjectUpdate};
use aurora_prim::{ExtraParams, TextureEntry, VolumeParams, te::TextureFace};
use glam::{Quat, Vec3};
use std::collections::HashMap;
use std::sync::Arc;
use uuid::Uuid;

pub const BIN: u32 = 99770;
const PERM_ALL: u32 = 0x7fff_ffff;
const DEMO_SCRIPT_ID: u128 = 0xA0E0_0000_0000_0000_0000_0000_0000_9001;

pub fn id(local: u32) -> Uuid {
    Uuid::from_u128(0xA0E0_0000_0000_0000_0000_0000_0000_0000 | local as u128)
}

pub fn script_item_id() -> Uuid {
    Uuid::from_u128(DEMO_SCRIPT_ID)
}

pub fn mode() -> Option<String> {
    std::env::var("AURORA_DEMO_CONTENTS_SCRIPT")
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

pub fn run() -> bool {
    mode().is_some_and(|m| m == "run")
}

fn task_item(parent: Uuid, n: u128, name: String, owner_mask: u32) -> TaskItem {
    TaskItem {
        item_id: Uuid::from_u128(0xA0E0_5C71_0000_0000_0000_0000_0000_0000 | n),
        parent_id: parent,
        creator_id: crate::demo::DEMO_AGENT,
        owner_id: crate::demo::DEMO_AGENT,
        last_owner_id: crate::demo::DEMO_AGENT,
        base_mask: PERM_ALL,
        owner_mask,
        next_owner_mask: perm::MOVE | perm::TRANSFER | perm::COPY | perm::MODIFY,
        asset_id: Uuid::from_u128(0xA0E0_5C71_A55E_0000_0000_0000_0000_0000 | n),
        asset_type: 6,
        inv_type: 6,
        sale_price: 10,
        name,
        creation_date: 1_700_000_000,
        ..Default::default()
    }
}

pub fn contents(container: Uuid) -> (Vec<TaskItem>, HashMap<Uuid, Vec<TaskItem>>) {
    let alpha = task_item(container, 1, aurora_i18n::tr!("contents-script-demo-alpha").to_owned(), PERM_ALL);
    let beta = task_item(container, 2, aurora_i18n::tr!("contents-script-demo-beta").to_owned(), PERM_ALL);
    let sealed = task_item(
        container,
        3,
        aurora_i18n::tr!("contents-script-demo-sealed").to_owned(),
        PERM_ALL & !perm::COPY,
    );
    let mut stored = HashMap::new();
    stored.insert(alpha.item_id, Vec::new());
    stored.insert(beta.item_id, Vec::new());
    stored.insert(sealed.item_id, Vec::new());
    (vec![alpha, beta, sealed], stored)
}

/// The demo script in the root inventory folder, listed by the simulated
/// inventory fetch and the picker.
pub fn script_item(folder: Uuid, owner: Uuid, name: &str) -> aurora_net::inventory::InvItem {
    aurora_net::inventory::InvItem {
        id: script_item_id(),
        parent: folder,
        name: name.to_owned(),
        desc: String::new(),
        asset_type: 10,
        inv_type: 10,
        asset_id: Uuid::from_u128(0xA0E0_5C71_5C71_0000_0000_0000_0000_0001),
        owner,
        creator: owner,
        base_mask: PERM_ALL,
        owner_mask: PERM_ALL,
        group_mask: 0,
        everyone_mask: 0,
        next_owner_mask: perm::MOVE | perm::TRANSFER | perm::COPY | perm::MODIFY,
        ..Default::default()
    }
}

pub fn folder_item(folder: Uuid, owner: Uuid, name: &str) -> Option<aurora_net::inventory::InvItem> {
    (mode().is_some() && folder == crate::demo::u(1)).then(|| script_item(folder, owner, name))
}

pub fn events(handle: u64, ground: f32) -> Vec<NetEvent> {
    let object = ObjectUpdate {
        local_id: BIN,
        full_id: id(BIN),
        parent_id: 0,
        pcode: aurora_prim::params::LL_PCODE_VOLUME,
        state: 0,
        crc: 0,
        material: 3,
        click_action: 0,
        scale: Vec3::new(1.0, 0.7, 0.6),
        position: Vec3::new(134.5, 124.5, ground + 0.3),
        rotation: Quat::IDENTITY,
        velocity: Vec3::ZERO,
        acceleration: Vec3::ZERO,
        angular_velocity: Vec3::ZERO,
        update_flags: crate::ui::context::flags::OBJECT_MODIFY
            | crate::ui::context::flags::OBJECT_MOVE
            | crate::ui::context::flags::OBJECT_COPY
            | crate::ui::context::flags::OBJECT_TRANSFER
            | crate::ui::context::flags::OBJECT_YOU_OWNER,
        owner_id: Uuid::nil(),
        volume: VolumeParams::default(),
        texture_entry: Some(Arc::new(TextureEntry {
            faces: vec![
                TextureFace {
                    texture: aurora_prim::te::BLANK_TEXTURE,
                    color: [0.25, 0.35, 0.45, 1.0],
                    ..Default::default()
                };
                6
            ],
        })),
        extra: ExtraParams::default(),
        name_values: String::new(),
        text: aurora_i18n::tr!("contents-script-demo-bin").into(),
        text_color: [232, 237, 251, 255],
        media_url: String::new(),
        tree_species: None,
        texture_anim: None,
        foot_plane: None,
        particles: Default::default(),
        sound: Default::default(),
    };
    vec![NetEvent::ObjectUpdates {
        handle,
        objects: vec![object],
    }]
}

/// Demo inventory cache may predate this scenario: make sure the demo script
/// is in the root folder before the picker lists scripts.
pub fn ensure_inventory(inv: &mut crate::world::inventory::Inventory, owner: Uuid, name: &str) {
    if mode().is_none() || inv.root.is_nil() || inv.items.contains_key(&script_item_id()) {
        return;
    }
    inv.add_items(vec![script_item(inv.root, owner, name)]);
}
