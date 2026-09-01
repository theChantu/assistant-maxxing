use std::fmt;

use sha2::{Digest, Sha256};
use thiserror::Error;

const MAX_EXTERNAL_ID_BYTES: usize = 512;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Transport(String);

impl Transport {
    pub(crate) fn new(value: impl Into<String>) -> Result<Self, TransportValueError> {
        let value = value.into();
        let valid = !value.is_empty()
            && value.len() <= 64
            && value
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_');
        if !valid {
            return Err(TransportValueError::Transport);
        }
        Ok(Self(value))
    }

    pub(crate) fn telegram() -> Self {
        Self("telegram".to_owned())
    }

    pub(crate) fn terminal() -> Self {
        Self("terminal".to_owned())
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Transport {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ExternalId(String);

impl ExternalId {
    pub(crate) fn new(value: impl Into<String>) -> Result<Self, TransportValueError> {
        let value = value.into();
        if value.trim().is_empty()
            || value.len() > MAX_EXTERNAL_ID_BYTES
            || value.chars().any(char::is_control)
        {
            return Err(TransportValueError::ExternalId);
        }
        Ok(Self(value))
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ExternalId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Principal {
    pub(crate) transport: Transport,
    pub(crate) external_id: ExternalId,
}

impl Principal {
    pub(crate) const fn new(transport: Transport, external_id: ExternalId) -> Self {
        Self {
            transport,
            external_id,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct OperationId(ExternalId);

impl OperationId {
    pub(crate) fn new(value: impl Into<String>) -> Result<Self, TransportValueError> {
        ExternalId::new(value).map(Self)
    }

    pub(crate) fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct SourceEvent {
    pub(crate) transport: Transport,
    pub(crate) scope: ExternalId,
    pub(crate) operation_id: OperationId,
    payload_sha256: String,
}

impl SourceEvent {
    pub(crate) fn new(
        transport: Transport,
        scope: ExternalId,
        operation_id: OperationId,
        payload: &[u8],
    ) -> Self {
        Self {
            transport,
            scope,
            operation_id,
            payload_sha256: format!("{:x}", Sha256::digest(payload)),
        }
    }

    pub(crate) fn from_stored(
        transport: Transport,
        scope: ExternalId,
        operation_id: OperationId,
        payload_sha256: String,
    ) -> Result<Self, TransportValueError> {
        if payload_sha256.len() != 64
            || !payload_sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(TransportValueError::PayloadHash);
        }
        Ok(Self {
            transport,
            scope,
            operation_id,
            payload_sha256,
        })
    }

    pub(crate) fn payload_sha256(&self) -> &str {
        &self.payload_sha256
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct DeliveryTarget {
    pub(crate) transport: Transport,
    pub(crate) address: ExternalId,
}

impl DeliveryTarget {
    pub(crate) const fn new(transport: Transport, address: ExternalId) -> Self {
        Self { transport, address }
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub(crate) enum TransportValueError {
    #[error("transport identifier is invalid")]
    Transport,

    #[error("external identifier is invalid")]
    ExternalId,

    #[error("source payload hash is invalid")]
    PayloadHash,
}

#[cfg(test)]
pub(crate) fn test_principal(id: impl Into<String>) -> Principal {
    Principal::new(
        Transport::new("test").unwrap(),
        ExternalId::new(id).unwrap(),
    )
}

#[cfg(test)]
pub(crate) fn test_delivery_target(address: impl Into<String>) -> DeliveryTarget {
    DeliveryTarget::new(
        Transport::new("test").unwrap(),
        ExternalId::new(address).unwrap(),
    )
}

#[cfg(test)]
mod tests {
    use super::{ExternalId, OperationId, SourceEvent, Transport};

    #[test]
    fn validates_transport_components() {
        assert!(Transport::new("http_api").is_ok());
        assert!(Transport::new("HTTP").is_err());
        assert!(ExternalId::new("scope:550e8400-e29b-41d4-a716-446655440000").is_ok());
        assert!(ExternalId::new("\n").is_err());
    }

    #[test]
    fn hashes_source_payload() {
        let event = SourceEvent::new(
            Transport::new("test").unwrap(),
            ExternalId::new("scope").unwrap(),
            OperationId::new("event").unwrap(),
            b"hello",
        );

        assert_eq!(
            event.payload_sha256(),
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );
    }
}
