use serde::{Deserialize, Serialize};

use crate::{RequestId, SessionId, validation::FieldError};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    BadRequest,
    Unauthorized,
    Forbidden,
    Conflict,
    LimitExceeded,
    RateLimited,
    ValidationFailed,
    NotFound,
    MethodNotAllowed,
    ServiceUnavailable,
    InternalError,
}

/// Safe public error payload. Internal causes belong in correlated server logs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiError {
    pub code: ErrorCode,
    pub message: String,
    pub request_id: RequestId,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<FieldError>,
    /// The action is allowed after recent reauthentication (code `forbidden`).
    /// Clients confirm the user's identity in place and retry the request once;
    /// older clients ignore the field and show the message.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reauthenticate: bool,
    /// With `reauthenticate`: the session that was refused (not a secret; it
    /// is listed among the account's sessions). A web client retrying after
    /// confirmation sends it back in [`crate::account::RETRY_SESSION_HEADER`],
    /// and the server refuses the retry if it now arrives on another session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<SessionId>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reauthentication_flag_is_optional_on_the_wire() {
        let id = "00000000-0000-0000-0000-000000000001";
        // Older servers never send the flag.
        let old: ApiError =
            serde_json::from_value(json!({"code": "forbidden", "message": "No", "request_id": id}))
                .unwrap();
        assert!(!old.reauthenticate);
        assert_eq!(old.session, None);
        assert!(
            serde_json::to_value(&old)
                .unwrap()
                .get("reauthenticate")
                .is_none()
        );
        assert!(serde_json::to_value(&old).unwrap().get("session").is_none());
        let ask = ApiError {
            reauthenticate: true,
            session: Some(id.parse().unwrap()),
            ..old
        };
        let wire = serde_json::to_value(&ask).unwrap();
        assert_eq!(wire["reauthenticate"], json!(true));
        assert_eq!(wire["session"], json!(id));
        assert_eq!(serde_json::from_value::<ApiError>(wire).unwrap(), ask);
    }
}
