//! Runtime bitrate requests are control-plane acknowledgements, not throughput measurements.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BitrateUpdate {
    Unchanged,
    /// The backend accepted the target. Output rate must still be measured.
    Accepted,
    /// The running encoder and its target remain unchanged.
    RestartRequired,
}

/// Common envelope supported by the current CPU-sample encoder adapters.
/// Backends may impose additional limits; this does not declare GPU capabilities.
pub fn validate_bitrate(bps: u32) -> anyhow::Result<()> {
    anyhow::ensure!(
        (100_000..=200_000_000).contains(&bps),
        "bitrate must be between 100000 and 200000000 bps"
    );
    Ok(())
}

/// Commit the acknowledged target only after a checked backend call.
/// `apply` must return an error if the backend rejects the request.
pub fn apply_bitrate_request(
    current: &mut u32,
    requested: u32,
    apply: impl FnOnce(u32) -> anyhow::Result<()>,
) -> anyhow::Result<BitrateUpdate> {
    validate_bitrate(requested)?;
    if *current == requested {
        return Ok(BitrateUpdate::Unchanged);
    }
    apply(requested)?;
    *current = requested;
    Ok(BitrateUpdate::Accepted)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unchanged_does_not_touch_backend() {
        let mut target = 8_000_000;
        assert_eq!(
            apply_bitrate_request(&mut target, 8_000_000, |_| panic!("backend called")).unwrap(),
            BitrateUpdate::Unchanged
        );
    }

    #[test]
    fn invalid_request_preserves_target_without_backend_call() {
        for requested in [0, 99_999, 200_000_001, u32::MAX] {
            let mut target = 8_000_000;
            assert!(
                apply_bitrate_request(&mut target, requested, |_| panic!("backend called"))
                    .is_err()
            );
            assert_eq!(target, 8_000_000);
        }
        assert!(validate_bitrate(100_000).is_ok());
        assert!(validate_bitrate(200_000_000).is_ok());
    }

    #[test]
    fn failed_backend_call_preserves_target() {
        let mut target = 8_000_000;
        assert!(apply_bitrate_request(&mut target, 2_000_000, |_| {
            anyhow::bail!("injected backend failure")
        })
        .is_err());
        assert_eq!(target, 8_000_000);
    }

    #[test]
    fn accepted_is_only_a_checked_acknowledgement() {
        let mut target = 8_000_000;
        let result = apply_bitrate_request(&mut target, 2_000_000, |bps| {
            assert_eq!(bps, 2_000_000);
            Ok(())
        });
        assert_eq!(result.unwrap(), BitrateUpdate::Accepted);
        assert_eq!(target, 2_000_000);
    }
}
