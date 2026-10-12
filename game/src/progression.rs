use crate::item::ItemKind;
use serde::{Deserialize, Serialize};

pub(crate) const MAX_RUN_CREDITS: u32 = 100;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Upgrades {
    pub(crate) health: bool,
    pub(crate) wallet: bool,
    pub(crate) movement: bool,
    pub(crate) respite: bool,
    pub(crate) starters: u8,
}

impl Upgrades {
    pub(crate) fn max_health(self) -> u8 {
        5 + u8::from(self.health)
    }
    pub(crate) fn token_capacity(self) -> u8 {
        3 + u8::from(self.wallet)
    }
    pub(crate) fn is_valid(self) -> bool {
        self.starters & !7 == 0
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Profile {
    pub(crate) credits: u32,
    pub(crate) upgrades: Upgrades,
    pub(crate) starter: Option<ItemKind>,
}

pub(crate) const CATALOG: [(&str, u32); 7] = [
    ("BASIC NEEDS CERTIFICATION: +1 starting health", 20),
    ("CAPACITY TO RECEIVE: +1 token capacity", 12),
    ("FORWARD MOMENTUM: +5% movement speed", 18),
    ("REST IS PRODUCTIVE: +1 respite healing", 15),
    ("STARTER LICENSE: Used Tampon", 12),
    ("STARTER LICENSE: Spiked Drink", 12),
    ("STARTER LICENSE: Found in Mom's Drawer", 12),
];
const STARTERS: [ItemKind; 3] = [
    ItemKind::UsedTampon,
    ItemKind::SpikedDrink,
    ItemKind::FoundInMomsDrawer,
];

impl Profile {
    pub(crate) fn owns(&self, index: usize) -> bool {
        match index {
            0 => self.upgrades.health,
            1 => self.upgrades.wallet,
            2 => self.upgrades.movement,
            3 => self.upgrades.respite,
            4..=6 => self.upgrades.starters & (1 << (index - 4)) != 0,
            _ => false,
        }
    }
    pub(crate) fn buy(&mut self, index: usize) -> bool {
        let Some(&(_, cost)) = CATALOG.get(index) else {
            return false;
        };
        if self.owns(index) || self.credits < cost {
            return false;
        }
        self.credits -= cost;
        match index {
            0 => self.upgrades.health = true,
            1 => self.upgrades.wallet = true,
            2 => self.upgrades.movement = true,
            3 => self.upgrades.respite = true,
            _ => self.upgrades.starters |= 1 << (index - 4),
        }
        true
    }
    pub(crate) fn cycle_starter(&mut self) {
        let current = self
            .starter
            .and_then(|kind| STARTERS.iter().position(|candidate| *candidate == kind))
            .map_or(0, |index| index + 1);
        for step in 1..=4 {
            let next = (current + step) % 4;
            if next == 0 {
                self.starter = None;
                break;
            }
            if self.owns(next + 3) {
                self.starter = Some(STARTERS[next - 1]);
                break;
            }
        }
    }
    pub(crate) fn is_valid(&self) -> bool {
        self.upgrades.is_valid()
            && self.starter.is_none_or(|kind| {
                STARTERS
                    .iter()
                    .position(|candidate| *candidate == kind)
                    .is_some_and(|index| self.owns(index + 4))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn purchases_are_capped_and_insufficient_funds_do_not_mutate() {
        let mut profile = Profile::default();
        assert!(!profile.buy(0));
        profile.credits = 100;
        assert!(profile.buy(0));
        assert_eq!(profile.credits, 80);
        assert!(!profile.buy(0));
        assert!(!profile.buy(99));
        assert_eq!(profile.upgrades.max_health(), 6);
    }
    #[test]
    fn starter_selection_only_cycles_owned_licenses_and_none() {
        let mut profile = Profile {
            credits: 100,
            ..Profile::default()
        };
        profile.cycle_starter();
        assert_eq!(profile.starter, None);
        assert!(profile.buy(5));
        profile.cycle_starter();
        assert_eq!(profile.starter, Some(ItemKind::SpikedDrink));
        assert!(profile.is_valid());
        profile.cycle_starter();
        assert_eq!(profile.starter, None);
    }
}
