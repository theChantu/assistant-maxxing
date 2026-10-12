use crate::item::ItemKind;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum PodState {
    Sealed,
    Active,
    Open,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum PodOffer {
    Item(ItemKind),
    Recovery,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct FulfillmentPod {
    pub(crate) state: PodState,
    pub(crate) partner: bool,
    pub(crate) offer: PodOffer,
    pub(crate) prepared: bool,
}

impl FulfillmentPod {
    pub(crate) fn new(kind: ItemKind, partner: bool) -> Self {
        Self {
            state: PodState::Sealed,
            partner,
            offer: PodOffer::Item(kind),
            prepared: false,
        }
    }
    pub(crate) fn label(self) -> &'static str {
        match self.offer {
            PodOffer::Item(kind) => kind.definition().name,
            PodOffer::Recovery => "RECOVER 2 HEALTH",
        }
    }
}
