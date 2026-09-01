use teloxide::Bot;

use crate::{terminal::TerminalDelivery, transport::Transport};

use super::{DeliveryAdapter, DeliveryEnvelope, DeliveryFailure, DeliveryFailureKind};

#[derive(Clone)]
pub(crate) struct DeliveryRouter {
    telegram: Option<Bot>,
    terminal: TerminalDelivery,
}

impl DeliveryRouter {
    pub(crate) fn new(telegram: Option<Bot>, terminal: TerminalDelivery) -> Self {
        Self { telegram, terminal }
    }
}

impl DeliveryAdapter for DeliveryRouter {
    async fn send(&self, delivery: DeliveryEnvelope<'_>) -> Result<(), DeliveryFailure> {
        if delivery.target.transport == Transport::terminal() {
            return self.terminal.send(delivery).await;
        }
        if delivery.target.transport == Transport::telegram()
            && let Some(bot) = &self.telegram
        {
            return bot.send(delivery).await;
        }
        Err(DeliveryFailure::new(
            DeliveryFailureKind::UnsupportedTransport,
        ))
    }
}
