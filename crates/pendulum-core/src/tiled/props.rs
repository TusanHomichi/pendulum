use kit_tiled::PropertyError;

use super::{TiledError, TiledProperty};

fn map_prop_err(err: PropertyError, name: &str, context: &str) -> TiledError {
    let reason = match err {
        PropertyError::Duplicate => "duplicate property".to_string(),
        PropertyError::ExpectedString => "expected string value".to_string(),
        PropertyError::ExpectedBool => "expected boolean value".to_string(),
        other => other.to_string(),
    };
    TiledError::InvalidProperty {
        context: context.to_string(),
        property: name.to_string(),
        reason,
    }
}

fn find_prop<'a>(
    props: &'a [TiledProperty],
    name: &str,
    context: &str,
) -> Result<Option<&'a TiledProperty>, TiledError> {
    kit_tiled::find_prop(props, name).map_err(|err| map_prop_err(err, name, context))
}

pub(super) fn get_string_prop(
    props: &[TiledProperty],
    name: &str,
    context: &str,
) -> Result<Option<String>, TiledError> {
    kit_tiled::get_str_prop(props, name)
        .map(|opt| opt.map(str::to_string))
        .map_err(|err| map_prop_err(err, name, context))
}

pub(super) fn get_non_empty_string_prop(
    props: &[TiledProperty],
    name: &str,
    context: &str,
) -> Result<Option<String>, TiledError> {
    Ok(get_string_prop(props, name, context)?.filter(|s| !s.trim().is_empty()))
}

pub(super) fn get_json_prop<T: serde::de::DeserializeOwned>(
    props: &[TiledProperty],
    name: &str,
    context: &str,
) -> Result<Option<T>, TiledError> {
    let Some(raw) = get_non_empty_string_prop(props, name, context)? else {
        return Ok(None);
    };
    serde_json::from_str(&raw)
        .map(Some)
        .map_err(|err| TiledError::InvalidProperty {
            context: context.to_string(),
            property: name.to_string(),
            reason: err.to_string(),
        })
}

pub(super) fn get_bool_prop(
    props: &[TiledProperty],
    name: &str,
    context: &str,
) -> Result<Option<bool>, TiledError> {
    kit_tiled::get_bool_prop(props, name).map_err(|err| map_prop_err(err, name, context))
}

pub(super) fn get_u8_prop(
    props: &[TiledProperty],
    name: &str,
    context: &str,
) -> Result<Option<u8>, TiledError> {
    let Some(prop) = find_prop(props, name, context)? else {
        return Ok(None);
    };
    let val = prop
        .value
        .as_i64()
        .ok_or_else(|| TiledError::InvalidProperty {
            context: context.to_string(),
            property: name.to_string(),
            reason: "expected integer value".to_string(),
        })?;
    u8::try_from(val)
        .map(Some)
        .map_err(|_| TiledError::InvalidProperty {
            context: context.to_string(),
            property: name.to_string(),
            reason: format!("integer {val} outside u8 range"),
        })
}

pub(super) fn get_i16_prop(
    props: &[TiledProperty],
    name: &str,
    context: &str,
) -> Result<Option<i16>, TiledError> {
    let Some(prop) = find_prop(props, name, context)? else {
        return Ok(None);
    };
    let val = prop
        .value
        .as_i64()
        .ok_or_else(|| TiledError::InvalidProperty {
            context: context.to_string(),
            property: name.to_string(),
            reason: "expected integer value".to_string(),
        })?;
    i16::try_from(val)
        .map(Some)
        .map_err(|_| TiledError::InvalidProperty {
            context: context.to_string(),
            property: name.to_string(),
            reason: format!("integer {val} outside i16 range"),
        })
}

pub(super) fn get_u32_prop(
    props: &[TiledProperty],
    name: &str,
    context: &str,
) -> Result<Option<u32>, TiledError> {
    let Some(prop) = find_prop(props, name, context)? else {
        return Ok(None);
    };
    let val = prop
        .value
        .as_u64()
        .ok_or_else(|| TiledError::InvalidProperty {
            context: context.to_string(),
            property: name.to_string(),
            reason: "expected positive integer value".to_string(),
        })?;
    let parsed = u32::try_from(val).map_err(|_| TiledError::InvalidProperty {
        context: context.to_string(),
        property: name.to_string(),
        reason: format!("integer {val} outside u32 range"),
    })?;
    if parsed == 0 {
        return Err(TiledError::InvalidProperty {
            context: context.to_string(),
            property: name.to_string(),
            reason: "target layer id must be >= 1".to_string(),
        });
    }
    Ok(Some(parsed))
}
