//! Desktop startup with a saved session: which refusals of the session
//! rotation mean "sign in again" and which mean "keep retrying".
use thiscord_shared::error::ErrorCode;

/// What to do after the server (or the network) refused a stored session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// The server rejected the session (revoked, expired or replayed).
    SignIn,
    /// No answer, an invalid answer or a temporary server failure.
    Retry,
}

/// `code` is `None` when the request got no (or no valid) answer.
pub fn refused(code: Option<ErrorCode>) -> Refused {
    match code {
        None
        | Some(
            ErrorCode::RateLimited
            | ErrorCode::ServiceUnavailable
            | ErrorCode::InternalError
            // A proxy or server that is being replaced, not this session.
            | ErrorCode::NotFound
            | ErrorCode::MethodNotAllowed,
        ) => Refused::Retry,
        Some(_) => Refused::SignIn,
    }
}

/// Automatic retry delay after `attempt` failures (1-based): 2 s doubling to
/// at most one minute.
pub fn retry_delay_ms(attempt: u32) -> u32 {
    2_000_u32
        .saturating_mul(1 << attempt.clamp(1, 6).saturating_sub(1))
        .min(60_000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_definitive_rejection_shows_sign_in() {
        assert_eq!(refused(Some(ErrorCode::Unauthorized)), Refused::SignIn);
        assert_eq!(refused(Some(ErrorCode::Forbidden)), Refused::SignIn);
        assert_eq!(refused(Some(ErrorCode::BadRequest)), Refused::SignIn);
        for code in [
            None,
            Some(ErrorCode::RateLimited),
            Some(ErrorCode::ServiceUnavailable),
            Some(ErrorCode::InternalError),
            Some(ErrorCode::NotFound),
        ] {
            assert_eq!(refused(code), Refused::Retry, "{code:?}");
        }
    }

    #[test]
    fn retries_back_off_to_a_minute() {
        let delays: Vec<_> = (1..=8).map(retry_delay_ms).collect();
        assert_eq!(
            delays,
            [2_000, 4_000, 8_000, 16_000, 32_000, 60_000, 60_000, 60_000]
        );
        assert_eq!(retry_delay_ms(0), 2_000);
        assert_eq!(retry_delay_ms(u32::MAX), 60_000);
    }
}
