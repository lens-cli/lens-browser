use crate::error::LensError;

const WINDOWS_RESERVED: &[&str] = &[
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

pub fn validate_profile_name(name: &str) -> Result<String, LensError> {
    if name.is_empty() {
        return Err(LensError::usage("invalid_profile_name", "Profile name is required."));
    }
    if name.len() > 64 {
        return Err(LensError::usage(
            "invalid_profile_name",
            "Profile name must be at most 64 characters.",
        ));
    }
    let mut chars = name.chars();
    let first = chars.next().unwrap();
    if !first.is_ascii_alphanumeric() {
        return Err(LensError::usage(
            "invalid_profile_name",
            "Profile name must be a single path component starting with a letter or digit.",
        ));
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        || name.ends_with('.')
    {
        return Err(LensError::usage(
            "invalid_profile_name",
            "Profile name must be a single path component: letters, digits, \".\", \"_\", \"-\", no trailing dot.",
        ));
    }
    if WINDOWS_RESERVED.contains(&name.to_ascii_lowercase().as_str()) {
        return Err(LensError::usage(
            "invalid_profile_name",
            format!("Profile name \"{name}\" is reserved on Windows."),
        ));
    }
    Ok(name.to_string())
}

pub fn validate_session_id(id: &str) -> Result<String, LensError> {
    let valid = id.len() == 14
        && id.starts_with("s_")
        && id[2..].chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase());
    if !valid {
        return Err(LensError::usage("invalid_session_id", "Invalid session id."));
    }
    Ok(id.to_string())
}

pub fn profile_key(name: &str) -> String {
    name.to_ascii_lowercase()
}
