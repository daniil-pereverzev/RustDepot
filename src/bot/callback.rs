//! THE callback-data codec (single system, AGENTS.md §5.1).
//!
//! Format: `rd.<action>.<arg1>.<arg2>...`
//! - total length must be <= 64 bytes (telegram limit), enforced at pack time;
//! - `action` is `[a-z0-9_]{1,24}`;
//! - at most 3 args, each `[A-Za-z0-9_-]{1,40}`;
//! - parsing is strict: anything malformed is rejected (None), never trusted.

pub const MAX_CALLBACK_BYTES: usize = 64;
pub const PREFIX: &str = "rd";
pub const MAX_ARGS: usize = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Callback {
    pub action: String,
    pub args: Vec<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum CallbackError {
    #[error("callback data too long: {0} bytes (max {MAX_CALLBACK_BYTES})")]
    TooLong(usize),
    #[error("invalid action: {0:?}")]
    InvalidAction(String),
    #[error("invalid argument: {0:?}")]
    InvalidArg(String),
    #[error("too many arguments: {0}")]
    TooManyArgs(usize),
}

fn valid_action(action: &str) -> bool {
    !action.is_empty()
        && action.len() <= 24
        && action
            .chars()
            .all(|c| c.is_ascii_lowercase() || c == '_' || c.is_ascii_digit())
}

fn valid_arg(arg: &str) -> bool {
    // Deliberately strict: args are ids, page numbers and short codes.
    !arg.is_empty()
        && arg.len() <= 40
        && arg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Pack an action with args into callback data.
pub fn pack(action: &str, args: &[&str]) -> Result<String, CallbackError> {
    if !valid_action(action) {
        return Err(CallbackError::InvalidAction(action.to_string()));
    }
    if args.len() > MAX_ARGS {
        return Err(CallbackError::TooManyArgs(args.len()));
    }
    for arg in args {
        if !valid_arg(arg) {
            return Err(CallbackError::InvalidArg((*arg).to_string()));
        }
    }
    let mut out = String::with_capacity(32);
    out.push_str(PREFIX);
    out.push('.');
    out.push_str(action);
    for arg in args {
        out.push('.');
        out.push_str(arg);
    }
    if out.len() > MAX_CALLBACK_BYTES {
        return Err(CallbackError::TooLong(out.len()));
    }
    Ok(out)
}

/// Parse callback data. Returns `None` for anything malformed or foreign.
pub fn parse(data: &str) -> Option<Callback> {
    if data.len() > MAX_CALLBACK_BYTES || data.len() < 4 {
        return None;
    }
    let mut parts = data.split('.');
    if parts.next()? != PREFIX {
        return None;
    }
    let action = parts.next()?;
    if !valid_action(action) {
        return None;
    }
    let args: Vec<String> = parts.map(str::to_string).collect();
    if args.len() > MAX_ARGS || args.iter().any(|a| !valid_arg(a)) {
        return None;
    }
    Some(Callback {
        action: action.to_string(),
        args,
    })
}

impl Callback {
    /// Parse arg `index` as i64. Returns None when missing or malformed.
    pub fn arg_i64(&self, index: usize) -> Option<i64> {
        self.args.get(index)?.parse().ok()
    }

    /// Parse arg `index` as u32 (page numbers etc.).
    pub fn arg_u32(&self, index: usize) -> Option<u32> {
        self.args.get(index)?.parse().ok()
    }

    /// Parse arg `index` as usize.
    pub fn arg_usize(&self, index: usize) -> Option<usize> {
        self.args.get(index)?.parse().ok()
    }

    pub fn arg_str(&self, index: usize) -> Option<&str> {
        self.args.get(index).map(String::as_str)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let data = pack("cat", &["42", "3"]).unwrap();
        assert_eq!(data, "rd.cat.42.3");
        let cb = parse(&data).unwrap();
        assert_eq!(cb.action, "cat");
        assert_eq!(cb.arg_i64(0), Some(42));
        assert_eq!(cb.arg_u32(1), Some(3));
        assert_eq!(cb.arg_i64(2), None);
    }

    #[test]
    fn rejects_foreign_and_malformed() {
        assert!(parse("other.cat.1").is_none());
        assert!(parse("rd").is_none());
        assert!(parse("rd..1").is_none());
        assert!(parse("rd.CAT.1").is_none());
        assert!(parse("rd.cat.").is_none());
        assert!(parse("rd.cat.a.b.c.d").is_none());
        assert!(parse("rd.cat.{bad}").is_none());
        let long = format!("rd.cat.{}", "x".repeat(100));
        assert!(parse(&long).is_none());
    }

    #[test]
    fn pack_enforces_limits() {
        assert!(pack("cat", &["x".repeat(40).as_str()]).is_ok());
        assert!(pack("cat", &["x".repeat(41).as_str()]).is_err());
        assert!(pack("a".repeat(25).as_str(), &[]).is_err());
        assert!(pack("cat", &["1", "2", "3", "4"]).is_err());
        assert!(pack("cat", &["a.b"]).is_err());
        // total length limit
        let y = "y".repeat(40);
        let z = "z".repeat(40);
        let args = [y.as_str(), z.as_str()];
        assert!(matches!(
            pack("action_with_long_name", &args),
            Err(CallbackError::TooLong(_))
        ));
    }

    #[test]
    fn unicode_args_rejected() {
        assert!(pack("cat", &["привет"]).is_err());
        assert!(parse("rd.cat.привет").is_none());
    }
}
