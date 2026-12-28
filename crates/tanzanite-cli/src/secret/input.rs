//! Secret values never travel through the argument parser or diagnostic strings.
use std::io::{self, IsTerminal, Read};

use anyhow::Result;
use tanzanite::secrets::MAX_VALUE_BYTES;

use crate::output;

pub(super) fn read(stdin: bool, from_env: Option<&str>, json: bool) -> Result<String> {
    if let Some(key) = from_env {
        if key.is_empty() || key.contains(['=', '\0']) {
            return Err(invalid("expected a variable name for --from-env"));
        }
        // VarError::NotUnicode contains the input. Never forward it to the caller.
        let value = std::env::var(key)
            .map_err(|_| invalid("the requested environment variable is missing or not UTF-8"))?;
        return validate(value);
    }

    let input = io::stdin();
    if !input.is_terminal() {
        return redirected(input.lock());
    }
    if stdin || json {
        return Err(invalid("pipe a secret to stdin or use --from-env NAME"));
    }
    let mut stderr = io::stderr().lock();
    let config = rpassword::ConfigBuilder::new()
        .output_writer(&mut stderr)
        .password_feedback_hide()
        .build();
    let value = rpassword::prompt_password_with_config("Secret value (hidden) ", config)
        .map_err(|_| invalid("unable to read a hidden secret from the terminal"))?;
    validate(value)
}

fn redirected(reader: impl Read) -> Result<String> {
    // Permit exactly one trailing CRLF or LF. One extra byte detects overflow
    // without waiting for EOF on a stream that already exceeds the limit.
    let mut bytes = Vec::new();
    reader
        .take((MAX_VALUE_BYTES + 3) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.last() == Some(&b'\n') {
        bytes.pop();
        if bytes.last() == Some(&b'\r') {
            bytes.pop();
        }
    }
    let value = String::from_utf8(bytes).map_err(|_| invalid("expected a UTF-8 secret"))?;
    validate(value)
}

fn validate(value: String) -> Result<String> {
    if value.is_empty() || value.contains('\0') {
        return Err(invalid("secrets cannot be empty or contain NUL"));
    }
    if value.len() > MAX_VALUE_BYTES {
        return Err(invalid("secret exceeds the 64 KiB limit"));
    }
    Ok(value)
}

fn invalid(message: &'static str) -> anyhow::Error {
    output::error("invalid_arguments", message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stdin_preserves_whitespace_and_strips_one_line_ending() {
        for (input, expected) in [
            ("  first\nsecond \r\n", "  first\nsecond "),
            ("test\n\n", "test\n"),
            ("test\r", "test\r"),
            ("  value  ", "  value  "),
        ] {
            assert_eq!(redirected(input.as_bytes()).unwrap(), expected);
        }
    }

    #[test]
    fn stdin_limit_includes_space_for_crlf_and_stops_reading_on_overflow() {
        let mut input = vec![b'x'; MAX_VALUE_BYTES];
        input.extend_from_slice(b"\r\n");
        assert_eq!(redirected(input.as_slice()).unwrap().len(), MAX_VALUE_BYTES);
        input.extend_from_slice(b"ignored");
        let mut cursor = io::Cursor::new(input);
        assert!(redirected(&mut cursor).is_err());
        assert_eq!(cursor.position(), (MAX_VALUE_BYTES + 3) as u64);
    }

    #[test]
    fn errors_never_include_invalid_secret_contents() {
        for input in [b"\r\n".as_slice(), b"hidden\0", b"hidden\xff"] {
            let error = redirected(input).unwrap_err();
            assert!(!format!("{error:?}").contains("hidden"));
        }
        assert!(read(false, Some("NAME=value"), false).is_err());
    }
}
