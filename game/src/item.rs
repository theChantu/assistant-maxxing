#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum ItemKind {
    UsedTampon,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ItemSlot {
    CursedPassive,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ItemDefinition {
    pub(crate) name: &'static str,
    pub(crate) slot: ItemSlot,
    pub(crate) benefit: &'static str,
    pub(crate) drawback: &'static str,
}

impl ItemKind {
    pub(crate) const fn definition(self) -> ItemDefinition {
        match self {
            Self::UsedTampon => ItemDefinition {
                name: "USED TAMPON",
                slot: ItemSlot::CursedPassive,
                benefit: "Enemies strongly prefer not to approach you.",
                drawback: "Room transitions risk an unnamed infection.",
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ItemInstance {
    pub(crate) kind: ItemKind,
    state: ItemState,
}

impl ItemInstance {
    pub(crate) const fn new(kind: ItemKind) -> Self {
        let state = match kind {
            ItemKind::UsedTampon => ItemState::UsedTampon {
                rooms_worn: 0,
                infected: false,
            },
        };
        Self { kind, state }
    }

    pub(crate) fn risk_percent(&self) -> Option<u32> {
        match self.state {
            ItemState::UsedTampon { rooms_worn, .. } => Some(infection_risk_percent(rooms_worn)),
        }
    }

    pub(crate) const fn is_infected(&self) -> bool {
        match self.state {
            ItemState::UsedTampon { infected, .. } => infected,
        }
    }

    fn on_room_entered(&mut self) {
        match &mut self.state {
            ItemState::UsedTampon {
                rooms_worn,
                infected,
            } => {
                *rooms_worn = rooms_worn.saturating_add(1);
                if !*infected && infection_occurs(*rooms_worn) {
                    *infected = true;
                }
            }
        }
    }

    fn effects(&self) -> ItemEffects {
        match self.state {
            ItemState::UsedTampon { infected, .. } => ItemEffects {
                repel_enemies: true,
                max_health_penalty: u8::from(infected),
                infect_enemies_on_contact: infected,
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ItemState {
    UsedTampon { rooms_worn: u32, infected: bool },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ItemEffects {
    pub(crate) repel_enemies: bool,
    pub(crate) max_health_penalty: u8,
    pub(crate) infect_enemies_on_contact: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Equipment {
    cursed_passive: Option<ItemInstance>,
}

impl Equipment {
    pub(crate) fn equipped(&self) -> Option<&ItemInstance> {
        self.cursed_passive.as_ref()
    }

    pub(crate) fn equip(&mut self, item: ItemInstance) -> Option<ItemInstance> {
        match item.kind.definition().slot {
            ItemSlot::CursedPassive => self.cursed_passive.replace(item),
        }
    }

    pub(crate) fn unequip(&mut self) -> Option<ItemInstance> {
        self.cursed_passive.take()
    }

    pub(crate) fn exchange_with(&mut self, offered: &mut Option<ItemInstance>) -> bool {
        let Some(item) = offered.take() else {
            return false;
        };
        *offered = self.equip(item);
        true
    }

    pub(crate) fn drop_into(&mut self, destination: &mut Option<ItemInstance>) -> bool {
        if destination.is_some() {
            return false;
        }
        *destination = self.unequip();
        destination.is_some()
    }

    pub(crate) fn on_room_entered(&mut self) {
        if let Some(item) = &mut self.cursed_passive {
            item.on_room_entered();
        }
    }

    pub(crate) fn effects(&self) -> ItemEffects {
        self.cursed_passive
            .as_ref()
            .map_or_else(ItemEffects::default, ItemInstance::effects)
    }
}

fn infection_risk_percent(rooms_worn: u32) -> u32 {
    5_u32.saturating_add(rooms_worn.saturating_mul(7)).min(60)
}

fn infection_occurs(rooms_worn: u32) -> bool {
    let deterministic_roll = rooms_worn.saturating_mul(37).saturating_add(11) % 100;
    deterministic_roll < infection_risk_percent(rooms_worn)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equipment_replaces_and_returns_item_instances_without_losing_state() {
        let mut equipment = Equipment::default();
        let first = ItemInstance::new(ItemKind::UsedTampon);
        assert_eq!(equipment.equip(first.clone()), None);

        let replacement = ItemInstance::new(ItemKind::UsedTampon);
        assert_eq!(equipment.equip(replacement), Some(first));
        assert!(equipment.unequip().is_some());
        assert!(equipment.equipped().is_none());
    }

    #[test]
    fn room_exchange_and_drop_operations_are_atomic() {
        let mut equipment = Equipment::default();
        let mut room_item = Some(ItemInstance::new(ItemKind::UsedTampon));
        assert!(equipment.exchange_with(&mut room_item));
        assert!(room_item.is_none());
        assert!(equipment.equipped().is_some());

        assert!(equipment.drop_into(&mut room_item));
        assert!(equipment.equipped().is_none());
        assert!(room_item.is_some());
        assert!(!equipment.drop_into(&mut room_item));
    }

    #[test]
    fn used_tampon_effects_are_derived_from_instance_state() {
        let mut equipment = Equipment::default();
        equipment.equip(ItemInstance::new(ItemKind::UsedTampon));
        assert!(equipment.effects().repel_enemies);
        assert_eq!(equipment.effects().max_health_penalty, 0);

        for _ in 0..3 {
            equipment.on_room_entered();
        }
        let effects = equipment.effects();
        assert_eq!(effects.max_health_penalty, 1);
        assert!(effects.infect_enemies_on_contact);
        assert!(equipment.equipped().is_some_and(ItemInstance::is_infected));
    }

    #[test]
    fn infection_risk_grows_but_remains_bounded() {
        assert_eq!(infection_risk_percent(0), 5);
        assert_eq!(infection_risk_percent(3), 26);
        assert_eq!(infection_risk_percent(1_000), 60);
        assert!(!infection_occurs(1));
        assert!(infection_occurs(3));
    }
}
