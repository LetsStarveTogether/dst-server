//! Host replies can expose explicit public facts, never local diagnostics.
use super::{REDACTED, text};
use crate::{
    host_error_capnp::failure,
    model::Error,
    rpc::{
        codec::{read_error_code, write_error_code},
        failure::{read_public, write_public},
    },
};
use anyhow::{Result, ensure};

pub(super) fn write_redacted(mut out: failure::Builder<'_>, error: &Error) {
    out.set_code(write_error_code(error.code));
    out.set_message(REDACTED);
}

pub(super) fn write_error(mut out: failure::Builder<'_>, error: &Error) -> Result<()> {
    out.set_code(write_error_code(error.code));
    out.set_message(error.message.as_str());
    if let Some(details) = error.public() {
        write_public(out.init_details(), details)?;
    }
    Ok(())
}

pub(super) fn read_error(input: failure::Reader<'_>) -> Result<Error> {
    ensure!(input.has_message(), "missing error message");
    let mut error = Error::new(
        read_error_code(input.get_code()?),
        text(input.get_message())?,
    );
    if input.has_details() {
        error = error.with_public(read_public(input.get_details()?)?);
    }
    Ok(error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ErrorCode, PublicError};
    use capnp::message::TypedBuilder;
    use serde_json::json;

    #[test]
    fn remote_failures_preserve_only_explicit_public_facts() -> Result<()> {
        let mut message = TypedBuilder::<failure::Owned>::new_default();
        let error = Error::new(ErrorCode::PartialFailure, "cannot deploy");
        let public = error.clone().with_public(PublicError {
            number: Some(0),
            submitted: Some(false),
            applied: Some(true),
            ..Default::default()
        });
        write_error(message.init_root(), &public)?;
        assert_eq!(read_error(message.get_root_as_reader()?)?, public);

        let private = error.clone().with_details(json!({
            "number": 0, "submitted": false, "applied": true, "operation_succeeded": true,
            "action": "private", "stage": "private", "field": "private", "operation_id": "private"
        }));
        write_error(message.init_root(), &private)?;
        let input = message.get_root_as_reader()?;
        assert!(!input.has_details());
        assert_eq!(read_error(input)?, error);
        Ok(())
    }

    #[test]
    fn failures_validate_room_numbers_in_both_directions() -> Result<()> {
        let mut message = TypedBuilder::<failure::Owned>::new_default();
        let error = Error::new(ErrorCode::Busy, "busy");
        let invalid = error.clone().with_public(PublicError {
            number: Some(300),
            ..Default::default()
        });
        assert!(write_error(message.init_root(), &invalid).is_err());
        write_error(message.init_root(), &error)?;
        message
            .get_root()?
            .init_details()
            .init_number()
            .set_value(300);
        assert!(read_error(message.get_root_as_reader()?).is_err());
        Ok(())
    }
}
