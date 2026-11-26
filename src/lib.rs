//! Swarmplay core crate.

/// Human-readable application name.
pub const APP_NAME: &str = "Swarmplay";

/// Crate version string.
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_constants_are_non_empty() {
        assert_eq!(APP_NAME, "Swarmplay");
        assert!(!APP_VERSION.is_empty());
    }
}
