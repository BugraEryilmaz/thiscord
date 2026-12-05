use serde::{Deserialize, Serialize};

use crate::{RequestId, validation::FieldError};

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
        assert!(
            serde_json::to_value(&old)
                .unwrap()
                .get("reauthenticate")
                .is_none()
        );
        let ask = ApiError {
            reauthenticate: true,
            ..old
        };
        assert_eq!(
            serde_json::to_value(&ask).unwrap()["reauthenticate"],
            json!(true)
        );
    }
}
