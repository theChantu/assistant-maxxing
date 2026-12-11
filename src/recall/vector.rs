//! Embedding vectors as stored in SQLite: little-endian `f32` BLOBs of unit length, so a dot
//! product is their cosine similarity.

/// The bytes stored for `vector`.
pub(crate) fn encode(vector: &[f32]) -> Vec<u8> {
    vector
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect()
}

/// The vector stored as `bytes`, or `None` when they are not a whole number of `f32`s.
pub(crate) fn decode(bytes: &[u8]) -> Option<Vec<f32>> {
    if bytes.is_empty() || !bytes.len().is_multiple_of(4) {
        return None;
    }
    Some(
        bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|chunk| f32::from_le_bytes(*chunk))
            .collect(),
    )
}

/// The cosine similarity of two unit-length vectors, or `None` when their lengths differ (for
/// example a vector from another model).
pub(crate) fn similarity(left: &[f32], right: &[f32]) -> Option<f32> {
    (left.len() == right.len()).then(|| left.iter().zip(right).map(|(a, b)| a * b).sum())
}

/// `vector` scaled to unit length; a zero vector stays zero.
pub(crate) fn normalized(mut vector: Vec<f32>) -> Vec<f32> {
    let length = vector.iter().map(|value| value * value).sum::<f32>().sqrt();
    if length > 0.0 {
        vector.iter_mut().for_each(|value| *value /= length);
    }
    vector
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_vector_survives_storage() {
        let vector = vec![0.25, -1.5, 3.0];
        assert_eq!(decode(&encode(&vector)), Some(vector));
        assert_eq!(decode(&[1, 2, 3]), None);
        assert_eq!(decode(&[]), None);
    }

    #[test]
    fn similarity_is_the_cosine_of_unit_vectors() {
        let a = normalized(vec![3.0, 4.0]);
        let b = normalized(vec![6.0, 8.0]);
        let c = normalized(vec![-4.0, 3.0]);
        assert!((similarity(&a, &b).unwrap() - 1.0).abs() < 1e-6);
        assert!(similarity(&a, &c).unwrap().abs() < 1e-6);
        assert_eq!(similarity(&a, &[1.0, 0.0, 0.0]), None);
        assert_eq!(normalized(vec![0.0, 0.0]), vec![0.0, 0.0]);
    }
}
