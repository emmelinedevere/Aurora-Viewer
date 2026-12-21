//! How important a bar control is when the room runs short: the hide/show
//! ranking used by the responsive bars. Lower rank gives way first; equal
//! ranks hide from the bar's end. The table is compiled in, never saved in
//! the interface layouts or editable from the interface.

/// A compiled-in priority. Larger values matter more.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Priority(pub u16);

impl Priority {
    pub const CHAT: Self = Self(1000);
    pub const FALLBACK: Self = Self(500);
}

/// Default priority of a toolbar command or live chrome block.
pub fn command(command: &str) -> Priority {
    use Priority as P;
    match command {
        "bar_chat" => P::CHAT,
        "bar_volume" => P(980),
        "bar_notifications" => P(970),
        "bar_music" => P(960),
        "bar_media" => P(950),
        "aurora_menu" => P(940),
        "preferences" => P(930),
        "bar_navigation" => P(920),
        "bar_status" | "bar_account" => P(910),
        "bar_system" => P(700),
        "bar_conversations" | "conversations" => P(900),
        "speak" | "voice" => P(890),
        "location_bar" => P(880),
        "people" | "friends" => P(870),
        "inventory" => P(860),
        "appearance" => P(850),
        "snapshot" => P(840),
        "mouselook" => P(830),
        "sit" => P(820),
        "ao" | "ao_mini" => P(810),
        "places" => P(800),
        "worldmap" => P(790),
        "minimap" => P(780),
        "search" => P(770),
        "gestures" => P(750),
        "move" => P(740),
        "view" => P(730),
        "bar_balance" => P(710),
        "bar_clock" => P(700),
        "movelock" => P(690),
        "bar_fps" => P(680),
        "bar_ping" => P(670),
        "bar_network" => P(660),
        "vr_view" => P(650),
        "director" => P(640),
        "drawer:interfaces" => P(630),
        "drawer:import_bar" => P(620),
        "build_edit" => P(600),
        "build_create" => P(590),
        "build_land" => P(580),
        "report_bug" => P(570),
        _ => P::FALLBACK,
    }
}

/// Default priority of a sub-control of a composite block.
pub fn leaf(leaf: &str) -> Priority {
    use Priority as P;
    match leaf {
        "place.nav" => P(920),
        "place.info" => P(880),
        "place.rights" => P(760),
        "place.star" => P(610),
        "thumbnails" => P(720),
        "account.status" => P(910),
        "account.balance" => P(710),
        other => command(other),
    }
}

/// A control the allocator never hides (it still takes its minimum state).
pub fn essential(command: &str) -> bool {
    command == "bar_chat"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_is_above_the_agreed_top_and_bottom_orders() {
        assert!(Priority::CHAT > command("bar_volume"));
        assert!(command("bar_volume") > command("bar_notifications"));
        assert!(command("bar_notifications") > command("bar_music"));
        assert!(command("bar_music") > command("bar_media"));
        assert!(command("bar_media") > command("aurora_menu"));
        assert!(command("aurora_menu") > command("preferences"));
        assert!(command("preferences") > command("bar_navigation"));
        assert!(command("bar_conversations") > command("speak"));
        assert!(command("speak") > command("people"));
        assert!(command("inventory") > command("build_edit"));
        assert!(command("build_edit") > command("report_bug"));
        assert!(command("report_bug") > Priority::FALLBACK);
    }

    #[test]
    fn aliases_share_their_priority() {
        assert_eq!(command("bar_conversations"), command("conversations"));
        assert_eq!(command("people"), command("friends"));
        assert_eq!(command("speak"), command("voice"));
        assert_eq!(command("ao"), command("ao_mini"));
    }

    #[test]
    fn place_parts_are_ranked_apart() {
        assert!(leaf("place.nav") > leaf("place.info"));
        assert!(leaf("place.info") > leaf("place.rights"));
        assert!(leaf("place.rights") > leaf("place.star"));
    }
}
