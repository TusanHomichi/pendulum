use super::{TiledError, TiledProperty};

fn find_prop<'a>(
    props: &'a [TiledProperty],
    name: &str,
    context: &str,
) -> Result<Option<&'a TiledProperty>, TiledError> {
    let mut matches = props.iter().filter(|p| p.name == name);
    let Some(first) = matches.next() else {
        return Ok(None);
    };
    if matches.next().is_some() {
        return Err(TiledError::InvalidProperty {
            context: context.to_string(),
            property: name.to_string(),
            reason: "duplicate property".to_string(),
        });
    }
    Ok(Some(first))
}

pub(super) fn get_string_prop(
    props: &[TiledProperty],
    name: &str,
    context: &str,
) -> Result<Option<String>, TiledError> {
    let Some(prop) = find_prop(props, name, context)? else {
        return Ok(None);
    };
    prop.value
        .as_str()
        .map(|s| Some(s.to_string()))
        .ok_or_else(|| TiledError::InvalidProperty {
            context: context.to_string(),
            property: name.to_string(),
            reason: "expected string value".to_string(),
        })
}

pub(super) fn get_non_empty_string_prop(
    props: &[TiledProperty],
    name: &str,
    context: &str,
) -> Result<Option<String>, TiledError> {
    Ok(get_string_prop(props, name, context)?.filter(|s| !s.trim().is_empty()))
}

pub(super) fn get_bool_prop(
    props: &[TiledProperty],
    name: &str,
    context: &str,
) -> Result<Option<bool>, TiledError> {
    let Some(prop) = find_prop(props, name, context)? else {
        return Ok(None);
    };
    prop.value
        .as_bool()
        .map(Some)
        .ok_or_else(|| TiledError::InvalidProperty {
            context: context.to_string(),
            property: name.to_string(),
            reason: "expected boolean value".to_string(),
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
