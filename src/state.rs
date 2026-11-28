use serde::Serialize;

/// CasaOS-compatible response envelope: `{ success, message, data }`
#[derive(Serialize, Debug)]
pub struct Result<T: Serialize> {
    pub success: i32,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<T>,
}

impl<T: Serialize> Result<T> {
    pub fn ok(data: T) -> Self {
        Result {
            success: 200,
            message: "ok".into(),
            data: Some(data),
        }
    }

    pub fn err(code: i32, msg: &str) -> Self {
        Result {
            success: code,
            message: msg.into(),
            data: None,
        }
    }
}