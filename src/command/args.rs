//! Argument helpers shared by command handlers.

use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::transport::SourceEvent;

pub(crate) fn split_argument(value: &str) -> Option<(&str, &str)> {
    let value = value.trim_start();
    let split_at = value.find(char::is_whitespace)?;
    let remainder = value[split_at..].trim_start();
    (!remainder.is_empty()).then_some((&value[..split_at], remainder))
}

pub(crate) fn valid_uuid(value: &str) -> bool {
    Uuid::parse_str(value).is_ok()
}

pub(crate) fn positive_u32(value: &str) -> Option<u32> {
    value.parse().ok().filter(|value| *value > 0)
}

pub(crate) fn productivity_idempotency_key(
    domain: &str,
    source: &SourceEvent,
    action: &str,
) -> String {
    let mut hash = Sha256::new();
    for field in [
        action.as_bytes(),
        source.transport.as_str().as_bytes(),
        source.scope.as_str().as_bytes(),
        source.operation_id.as_str().as_bytes(),
    ] {
        hash.update((field.len() as u64).to_be_bytes());
        hash.update(field);
    }
    let digest = format!("{:x}", hash.finalize());
    format!("{domain}:v1:{}", &digest[..32])
}

#[cfg(test)]
mod tests {
    use super::{positive_u32, valid_uuid};

    #[test]
    fn validates_ids_and_positive_numbers() {
        assert!(valid_uuid("550e8400-e29b-41d4-a716-446655440000"));
        assert!(!valid_uuid("550e8400"));
        assert_eq!(positive_u32("42"), Some(42));
        assert_eq!(positive_u32("0"), None);
        assert_eq!(positive_u32("no"), None);
    }
}
