use serde::{Deserialize, Serialize};

const SPIKED_DRINK_SLEEP_CHANCE_PERCENT: u8 = 10;
const MASSAGER_MAX_VIBRATION: u8 = 5;
const MASSAGER_SHOT_DECAY_DELAY_TICKS: u16 = 90;
const MASSAGER_DECAY_INTERVAL_TICKS: u16 = 30;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(crate) enum ItemKind {
    UsedTampon,
    SpikedDrink,
    FoundInMomsDrawer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ItemSlot {
    CursedPassive,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ItemDefinition {
    pub(crate) name: &'static str,
    pub(crate) description: &'static str,
    pub(crate) slot: ItemSlot,
    pub(crate) benefit: &'static str,
    pub(crate) drawback: &'static str,
}

impl ItemKind {
    pub(crate) const fn definition(self) -> ItemDefinition {
        match self {
            Self::UsedTampon => ItemDefinition {
                name: "USED TAMPON",
                description: "It is exactly what it looks like. You should not be holding it.",
                slot: ItemSlot::CursedPassive,
                benefit: "Enemies avoid you; shots shove them hard enough to set up wall slams.",
                drawback: "Room transitions risk an unnamed infection.",
            },
            Self::SpikedDrink => ItemDefinition {
                name: "SPIKED DRINK",
                description: "An unattended cocktail with a chemical aftertaste and no paper trail.",
                slot: ItemSlot::CursedPassive,
                benefit: "Faster fire and projectiles; each shot ricochets once off cover or walls.",
                drawback: "Aim sways while firing; new rooms may cause sudden sleep.",
            },
            Self::FoundInMomsDrawer => ItemDefinition {
                name: "FOUND IN MOM'S DRAWER",
                description: "A humming 'personal massager' with sticky residue dried around the base. It's probably lotion. Please let it be lotion.",
                slot: ItemSlot::CursedPassive,
                benefit: "Sustained fire grants up to 50% fire rate; at full vibration shots pierce one enemy.",
                drawback: "Higher settings cause increasingly violent aim wobble.",
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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
            ItemKind::SpikedDrink => ItemState::SpikedDrink { rooms_sampled: 0 },
            ItemKind::FoundInMomsDrawer => ItemState::FoundInMomsDrawer {
                vibration: 0,
                decay_ticks_remaining: 0,
            },
        };
        Self { kind, state }
    }

    pub(crate) fn risk_percent(&self) -> Option<u32> {
        match self.state {
            ItemState::UsedTampon { rooms_worn, .. } => Some(infection_risk_percent(rooms_worn)),
            ItemState::SpikedDrink { .. } => None,
            ItemState::FoundInMomsDrawer { .. } => None,
        }
    }

    pub(crate) const fn is_infected(&self) -> bool {
        match self.state {
            ItemState::UsedTampon { infected, .. } => infected,
            ItemState::SpikedDrink { .. } => false,
            ItemState::FoundInMomsDrawer { .. } => false,
        }
    }

    pub(crate) fn vibration_percent(&self) -> Option<u8> {
        match self.state {
            ItemState::FoundInMomsDrawer { vibration, .. } => {
                let bounded = vibration.min(MASSAGER_MAX_VIBRATION);
                Some((u16::from(bounded) * 100 / u16::from(MASSAGER_MAX_VIBRATION)) as u8)
            }
            ItemState::UsedTampon { .. } | ItemState::SpikedDrink { .. } => None,
        }
    }

    const fn is_valid(&self) -> bool {
        matches!(
            (self.kind, &self.state),
            (ItemKind::UsedTampon, ItemState::UsedTampon { .. })
                | (ItemKind::SpikedDrink, ItemState::SpikedDrink { .. })
                | (
                    ItemKind::FoundInMomsDrawer,
                    ItemState::FoundInMomsDrawer {
                        vibration: 0..=MASSAGER_MAX_VIBRATION,
                        decay_ticks_remaining: 0..=MASSAGER_SHOT_DECAY_DELAY_TICKS,
                    }
                )
        )
    }

    fn on_room_entered(&mut self, first_visit: bool) -> ItemRoomEvent {
        match &mut self.state {
            ItemState::UsedTampon {
                rooms_worn,
                infected,
            } => {
                *rooms_worn = rooms_worn.saturating_add(1);
                if !*infected && infection_occurs(*rooms_worn) {
                    *infected = true;
                }
                ItemRoomEvent::default()
            }
            ItemState::SpikedDrink { rooms_sampled } => {
                if !first_visit {
                    return ItemRoomEvent::default();
                }
                *rooms_sampled = rooms_sampled.saturating_add(1);
                ItemRoomEvent {
                    fell_asleep: sleep_occurs(*rooms_sampled),
                }
            }
            ItemState::FoundInMomsDrawer { .. } => ItemRoomEvent::default(),
        }
    }

    fn on_shot_fired(&mut self) {
        if let ItemState::FoundInMomsDrawer {
            vibration,
            decay_ticks_remaining,
        } = &mut self.state
        {
            *vibration = vibration.saturating_add(1).min(MASSAGER_MAX_VIBRATION);
            *decay_ticks_remaining = MASSAGER_SHOT_DECAY_DELAY_TICKS;
        }
    }

    fn on_fixed_tick(&mut self) {
        let ItemState::FoundInMomsDrawer {
            vibration,
            decay_ticks_remaining,
        } = &mut self.state
        else {
            return;
        };
        if *decay_ticks_remaining > 0 {
            *decay_ticks_remaining -= 1;
        } else if *vibration > 0 {
            *vibration -= 1;
            *decay_ticks_remaining = if *vibration > 0 {
                MASSAGER_DECAY_INTERVAL_TICKS
            } else {
                0
            };
        }
    }

    fn effects(&self) -> ItemEffects {
        match self.state {
            ItemState::UsedTampon { infected, .. } => ItemEffects {
                repel_enemies: true,
                max_health_penalty: u8::from(infected),
                infect_enemies_on_contact: infected,
                fire_rate_multiplier: 1.0,
                projectile_speed_multiplier: 1.0,
                maximum_aim_sway_radians: 0.0,
                sleep_chance_percent: 0,
                knockback_multiplier: 3.5,
                ..ItemEffects::default()
            },
            ItemState::SpikedDrink { .. } => ItemEffects {
                fire_rate_multiplier: 1.6,
                projectile_speed_multiplier: 1.35,
                maximum_aim_sway_radians: 0.14,
                sleep_chance_percent: SPIKED_DRINK_SLEEP_CHANCE_PERCENT,
                ricochets: 1,
                ..ItemEffects::default()
            },
            ItemState::FoundInMomsDrawer { vibration, .. } => ItemEffects {
                fire_rate_multiplier: 1.0 + f32::from(vibration.min(MASSAGER_MAX_VIBRATION)) * 0.1,
                maximum_aim_sway_radians: f32::from(vibration.min(MASSAGER_MAX_VIBRATION)) * 0.025,
                pierces: u8::from(vibration >= MASSAGER_MAX_VIBRATION),
                ..ItemEffects::default()
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum ItemState {
    UsedTampon {
        rooms_worn: u32,
        infected: bool,
    },
    SpikedDrink {
        rooms_sampled: u32,
    },
    FoundInMomsDrawer {
        vibration: u8,
        decay_ticks_remaining: u16,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ItemEffects {
    pub(crate) ricochets: u8,
    pub(crate) pierces: u8,
    pub(crate) knockback_multiplier: f32,
    pub(crate) repel_enemies: bool,
    pub(crate) max_health_penalty: u8,
    pub(crate) infect_enemies_on_contact: bool,
    pub(crate) fire_rate_multiplier: f32,
    pub(crate) projectile_speed_multiplier: f32,
    pub(crate) maximum_aim_sway_radians: f32,
    pub(crate) sleep_chance_percent: u8,
}

impl Default for ItemEffects {
    fn default() -> Self {
        Self {
            ricochets: 0,
            pierces: 0,
            knockback_multiplier: 1.0,
            repel_enemies: false,
            max_health_penalty: 0,
            infect_enemies_on_contact: false,
            fire_rate_multiplier: 1.0,
            projectile_speed_multiplier: 1.0,
            maximum_aim_sway_radians: 0.0,
            sleep_chance_percent: 0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ItemRoomEvent {
    pub(crate) fell_asleep: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Equipment {
    cursed_passive: Option<ItemInstance>,
}

impl Equipment {
    pub(crate) fn is_valid(&self) -> bool {
        self.cursed_passive
            .as_ref()
            .is_none_or(ItemInstance::is_valid)
    }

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

    pub(crate) fn on_room_entered(&mut self, first_visit: bool) -> ItemRoomEvent {
        if let Some(item) = &mut self.cursed_passive {
            return item.on_room_entered(first_visit);
        }
        ItemRoomEvent::default()
    }

    pub(crate) fn on_shot_fired(&mut self) {
        if let Some(item) = &mut self.cursed_passive {
            item.on_shot_fired();
        }
    }

    pub(crate) fn on_fixed_tick(&mut self) {
        if let Some(item) = &mut self.cursed_passive {
            item.on_fixed_tick();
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

fn sleep_occurs(rooms_sampled: u32) -> bool {
    rooms_sampled.saturating_mul(37).saturating_add(11) % 100
        < u32::from(SPIKED_DRINK_SLEEP_CHANCE_PERCENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tactical_effects_are_distinct_and_piercing_requires_sustained_fire() {
        let tampon = ItemInstance::new(ItemKind::UsedTampon).effects();
        assert_eq!(tampon.knockback_multiplier, 3.5);
        assert_eq!((tampon.ricochets, tampon.pierces), (0, 0));
        let drink = ItemInstance::new(ItemKind::SpikedDrink).effects();
        assert_eq!((drink.ricochets, drink.pierces), (1, 0));
        let mut massager = ItemInstance::new(ItemKind::FoundInMomsDrawer);
        for _ in 0..MASSAGER_MAX_VIBRATION {
            assert_eq!(massager.effects().pierces, 0);
            massager.on_shot_fired();
        }
        assert_eq!(massager.effects().pierces, 1);
        for _ in 0..1000 {
            massager.on_shot_fired();
        }
        assert_eq!(massager.effects().pierces, 1);
        for _ in 0..=MASSAGER_SHOT_DECAY_DELAY_TICKS {
            massager.on_fixed_tick();
        }
        assert_eq!(massager.effects().pierces, 0);
        assert_eq!(ItemEffects::default().ricochets, 0);
    }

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
            equipment.on_room_entered(true);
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

    #[test]
    fn spiked_drink_modifies_shots_and_only_rolls_sleep_on_first_visits() {
        let mut equipment = Equipment::default();
        equipment.equip(ItemInstance::new(ItemKind::SpikedDrink));
        let effects = equipment.effects();
        assert!(effects.fire_rate_multiplier > 1.0);
        assert!(effects.projectile_speed_multiplier > 1.0);
        assert!(effects.maximum_aim_sway_radians > 0.0);
        assert_eq!(
            effects.sleep_chance_percent,
            SPIKED_DRINK_SLEEP_CHANCE_PERCENT
        );

        for _ in 0..7 {
            assert!(!equipment.on_room_entered(true).fell_asleep);
            assert!(!equipment.on_room_entered(false).fell_asleep);
        }
        assert!(equipment.on_room_entered(true).fell_asleep);
    }

    #[test]
    fn spiked_drink_sleep_rate_is_ten_percent_over_a_full_roll_cycle() {
        let sleep_count = (1..=100).filter(|sample| sleep_occurs(*sample)).count();
        assert_eq!(sleep_count, usize::from(SPIKED_DRINK_SLEEP_CHANCE_PERCENT));
    }

    #[test]
    fn massager_vibration_ramps_caps_and_changes_derived_effects() {
        let mut equipment = Equipment::default();
        equipment.equip(ItemInstance::new(ItemKind::FoundInMomsDrawer));

        for _ in 0..10 {
            equipment.on_shot_fired();
        }

        assert_eq!(
            equipment
                .equipped()
                .and_then(ItemInstance::vibration_percent),
            Some(100)
        );
        let effects = equipment.effects();
        assert_eq!(effects.fire_rate_multiplier, 1.5);
        assert_eq!(effects.maximum_aim_sway_radians, 0.125);
    }

    #[test]
    fn massager_vibration_decay_is_delayed_deterministic_and_bounded() {
        let mut equipment = Equipment::default();
        equipment.equip(ItemInstance::new(ItemKind::FoundInMomsDrawer));
        equipment.on_shot_fired();
        equipment.on_shot_fired();

        for _ in 0..MASSAGER_SHOT_DECAY_DELAY_TICKS {
            equipment.on_fixed_tick();
        }
        assert_eq!(
            equipment
                .equipped()
                .and_then(ItemInstance::vibration_percent),
            Some(40)
        );
        equipment.on_fixed_tick();
        assert_eq!(
            equipment
                .equipped()
                .and_then(ItemInstance::vibration_percent),
            Some(20)
        );
        for _ in 0..=MASSAGER_DECAY_INTERVAL_TICKS {
            equipment.on_fixed_tick();
        }
        assert_eq!(
            equipment
                .equipped()
                .and_then(ItemInstance::vibration_percent),
            Some(0)
        );
    }

    #[test]
    fn massager_state_round_trips_without_losing_vibration() {
        let mut equipment = Equipment::default();
        equipment.equip(ItemInstance::new(ItemKind::FoundInMomsDrawer));
        for _ in 0..3 {
            equipment.on_shot_fired();
        }
        for _ in 0..17 {
            equipment.on_fixed_tick();
        }

        let encoded = serde_json::to_string(&equipment).expect("equipment serializes");
        let decoded: Equipment = serde_json::from_str(&encoded).expect("equipment deserializes");

        assert_eq!(decoded, equipment);
        assert_eq!(
            decoded.equipped().and_then(ItemInstance::vibration_percent),
            Some(60)
        );
    }

    #[test]
    fn malformed_item_state_is_rejected_and_derived_effects_remain_capped() {
        let invalid = ItemInstance {
            kind: ItemKind::FoundInMomsDrawer,
            state: ItemState::FoundInMomsDrawer {
                vibration: u8::MAX,
                decay_ticks_remaining: u16::MAX,
            },
        };
        assert!(!invalid.is_valid());
        assert_eq!(invalid.effects().fire_rate_multiplier, 1.5);
        assert_eq!(invalid.vibration_percent(), Some(100));

        let mismatched = ItemInstance {
            kind: ItemKind::UsedTampon,
            state: ItemState::SpikedDrink { rooms_sampled: 0 },
        };
        assert!(!mismatched.is_valid());
    }
}
