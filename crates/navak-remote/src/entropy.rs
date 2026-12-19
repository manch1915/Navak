//! Random bytes for codes and tokens, behind a trait so that tests can make collisions and
//! failures on purpose.

use crate::error::EntropyError;

/// A source of cryptographically secure random bytes.
pub trait Entropy: Send + Sync {
    /// Fill `buf` entirely, or fail.
    fn fill(&self, buf: &mut [u8]) -> Result<(), EntropyError>;
}

/// The operating system's generator.
#[derive(Debug, Clone, Copy, Default)]
pub struct OsEntropy;

impl Entropy for OsEntropy {
    fn fill(&self, buf: &mut [u8]) -> Result<(), EntropyError> {
        getrandom::fill(buf).map_err(|e| EntropyError(e.to_string()))
    }
}

/// `N` random bytes from `entropy`.
pub(crate) fn random_bytes<const N: usize>(entropy: &dyn Entropy) -> Result<[u8; N], EntropyError> {
    let mut buf = [0u8; N];
    entropy.fill(&mut buf)?;
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn os_entropy_should_not_repeat() {
        let a: [u8; 32] = random_bytes(&OsEntropy).unwrap();
        let b: [u8; 32] = random_bytes(&OsEntropy).unwrap();
        assert_ne!(a, b);
        assert_ne!(a, [0u8; 32]);
    }
}
