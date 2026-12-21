//! Shared width allocation for the bars: each leaf supplies its width states
//! from richest to most compact; the lowest-priority leaf gives way first
//! until the room is met. Equal priorities hide from the bar's end.

use crate::ui::toolbar::priority::Priority;

#[derive(Clone, Debug)]
pub struct Leaf {
    pub priority: Priority,
    /// Widths from the richest state to the most compact. The state after the
    /// last one is hidden.
    pub widths: Vec<f32>,
    /// Never hidden; it may still take a more compact state.
    pub essential: bool,
}

impl Leaf {
    pub fn new(priority: Priority, widths: impl IntoIterator<Item = f32>) -> Self {
        Self {
            priority,
            widths: widths.into_iter().collect(),
            essential: false,
        }
    }

    pub fn essential(mut self) -> Self {
        self.essential = true;
        self
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Allocation {
    /// Index into the leaf's widths; `widths.len()` means hidden.
    pub states: Vec<usize>,
}

impl Allocation {
    pub fn visible(&self, leaf: &Leaf, index: usize) -> bool {
        self.states.get(index).is_some_and(|&state| state < leaf.widths.len())
    }

    pub fn compact(&self, leaf: &Leaf, index: usize) -> bool {
        self.states.get(index).is_some_and(|&state| state > 0 && state < leaf.widths.len())
    }

    pub fn width(&self, leaf: &Leaf, index: usize) -> f32 {
        self.states
            .get(index)
            .and_then(|&state| leaf.widths.get(state))
            .copied()
            .unwrap_or(0.0)
    }

    pub fn total(&self, leaves: &[Leaf], gap: f32) -> f32 {
        total(leaves, &self.states, gap)
    }

    /// Give way on the lowest-priority leaf that can still shrink or hide.
    /// Equal priorities give way from the bar's end. Returns whether a leaf
    /// moved to a lower state.
    pub fn degrade(&mut self, leaves: &[Leaf]) -> bool {
        let mut chosen: Option<usize> = None;
        for (index, leaf) in leaves.iter().enumerate() {
            let Some(&state) = self.states.get(index) else {
                continue;
            };
            if state >= leaf.widths.len() {
                continue;
            }
            let next = state + 1;
            let hidden = next >= leaf.widths.len();
            if hidden && leaf.essential {
                continue;
            }
            let current = leaf.widths[state];
            let next_width = if hidden { 0.0 } else { leaf.widths[next] };
            if next_width >= current {
                continue;
            }
            let replace = chosen.is_none_or(|other: usize| {
                leaf.priority < leaves[other].priority || (leaf.priority == leaves[other].priority && index > other)
            });
            if replace {
                chosen = Some(index);
            }
        }
        let Some(index) = chosen else {
            return false;
        };
        self.states[index] += 1;
        true
    }
}

fn total(leaves: &[Leaf], states: &[usize], gap: f32) -> f32 {
    let mut width = 0.0;
    let mut visible = 0usize;
    for (leaf, &state) in leaves.iter().zip(states) {
        if state < leaf.widths.len() {
            width += leaf.widths[state];
            visible += 1;
        }
    }
    width + gap * visible.saturating_sub(1) as f32
}

pub fn allocate(leaves: &[Leaf], room: f32, gap: f32) -> Allocation {
    let mut plan = Allocation {
        states: vec![0usize; leaves.len()],
    };
    while plan.total(leaves, gap) > room + 0.5 {
        if !plan.degrade(leaves) {
            break;
        }
    }
    plan
}

#[cfg(test)]
mod tests {
    use super::*;

    fn leaf(priority: u16, width: f32) -> Leaf {
        Leaf::new(Priority(priority), [width])
    }

    #[test]
    fn lower_priority_gives_way_first() {
        let leaves = [leaf(900, 100.0), leaf(500, 100.0), leaf(700, 100.0)];
        let plan = allocate(&leaves, 230.0, 10.0);
        assert!(!plan.visible(&leaves[1], 1));
        assert!(plan.visible(&leaves[0], 0));
        assert!(plan.visible(&leaves[2], 2));
    }

    #[test]
    fn equal_priorities_hide_from_the_end() {
        let leaves = [leaf(600, 100.0), leaf(600, 100.0), leaf(600, 100.0)];
        let plan = allocate(&leaves, 230.0, 10.0);
        assert!(plan.visible(&leaves[0], 0));
        assert!(plan.visible(&leaves[1], 1));
        assert!(!plan.visible(&leaves[2], 2));
    }

    #[test]
    fn lower_priority_leaf_degrades_before_a_higher_one_is_hidden() {
        let leaves = [Leaf::new(Priority(400), [200.0, 120.0]), leaf(900, 100.0)];
        let plan = allocate(&leaves, 230.0, 10.0);
        assert!(plan.compact(&leaves[0], 0));
        assert_eq!(plan.width(&leaves[0], 0), 120.0);
        assert!(plan.visible(&leaves[1], 1));
    }

    #[test]
    fn essential_leaf_is_never_hidden() {
        let leaves = [leaf(1000, 100.0).essential(), leaf(900, 100.0)];
        let plan = allocate(&leaves, 50.0, 10.0);
        assert!(plan.visible(&leaves[0], 0));
        assert!(!plan.visible(&leaves[1], 1));
    }

    #[test]
    fn hidden_leaves_do_not_keep_gaps() {
        let leaves = [leaf(900, 100.0), leaf(500, 100.0), leaf(900, 100.0)];
        let plan = allocate(&leaves, 220.0, 10.0);
        assert!(plan.visible(&leaves[0], 0));
        assert!(!plan.visible(&leaves[1], 1));
        assert!(plan.visible(&leaves[2], 2));
    }
}
