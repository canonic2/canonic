//! Stable path-oriented diagnostics over prepared validator errors.

use super::ArgumentError;
use jsonschema::{
    ValidationError,
    error::{TypeKind, ValidationErrorKind},
};
use serde_json::Value;
use std::collections::BTreeSet;

pub(super) fn argument(
    schema: &Value,
    instance: &Value,
    error: &ValidationError<'_>,
    root: &str,
) -> ArgumentError {
    let (mut path, cursor) = location(instance, &error.instance_path().to_string(), root);
    let mismatch = || ArgumentError::new(&path, format!("{path} does not match its schema"));
    let message = match error.kind() {
        ValidationErrorKind::Required { property } => format!(
            "{path}.{} is required",
            property.as_str().unwrap_or("field")
        ),
        ValidationErrorKind::AdditionalProperties { unexpected } => {
            if let Some(field) = unexpected.first() {
                path.push('.');
                path.push_str(field);
            }
            format!("{path} is not a supported field")
        }
        ValidationErrorKind::Type { kind } => match kind {
            TypeKind::Single(kind) => format!("{path} must be {kind}"),
            TypeKind::Multiple(kinds) => format!(
                "{path} must be {}",
                kinds
                    .iter()
                    .map(|kind| kind.to_string())
                    .collect::<Vec<_>>()
                    .join(" or ")
            ),
        },
        ValidationErrorKind::Format { format } => format!("{path} must match format {format}"),
        ValidationErrorKind::Enum { options } => format!("{path} must match one of {options}"),
        ValidationErrorKind::Constant { expected_value } => {
            format!("{path} must match one of {expected_value}")
        }
        ValidationErrorKind::MinItems { limit } => format!(
            "{path} must contain at least {limit} items; received {}",
            cursor.as_array().map_or(0, Vec::len)
        ),
        ValidationErrorKind::MaxItems { limit } => format!(
            "{path} must contain at most {limit} items; received {}",
            cursor.as_array().map_or(0, Vec::len)
        ),
        ValidationErrorKind::MinProperties { limit } => {
            format!("{path} must contain at least {limit} fields")
        }
        ValidationErrorKind::MaxProperties { limit } => {
            format!("{path} must contain at most {limit} fields")
        }
        ValidationErrorKind::Minimum { .. } | ValidationErrorKind::Maximum { .. } => {
            let parent = error
                .schema_path()
                .to_string()
                .rsplit_once('/')
                .map_or_default(|(parent, _)| parent.to_owned());
            let schema = schema.pointer(&parent).unwrap_or(schema);
            if let (Some(min), Some(max)) = (schema.get("minimum"), schema.get("maximum")) {
                format!("{path} must be between {min} and {max}; received {cursor}")
            } else {
                return mismatch();
            }
        }
        ValidationErrorKind::AnyOf { context } | ValidationErrorKind::OneOfNotValid { context } => {
            let union = error.instance_path().to_string();
            if let Some(variant) = selected_variant(context, &union) {
                return union_argument(schema, instance, &[variant], root)
                    .unwrap_or_else(|| argument(schema, instance, &variant[0], root));
            }
            let fitting: Vec<_> = fitting_variants(context, &union)
                .into_iter()
                .map(|(variant, _)| variant)
                .collect();
            if let Some(error) = union_argument(schema, instance, &fitting, root) {
                return error;
            }
            if let Some(error) = missing_fields(&fitting, &union, &path) {
                return error;
            }
            return mismatch();
        }
        _ => return mismatch(),
    };
    ArgumentError::new(&path, message)
}

/// The errors of the one variant whose constant fields, such as `action`,
/// accept the value. The other variants describe different objects, so their
/// errors would mislead.
fn selected_variant<'a, 'i>(
    context: &'a [Vec<ValidationError<'i>>],
    union: &str,
) -> Option<&'a Vec<ValidationError<'i>>> {
    // The field at the union itself whose constant this error refuses.
    let refused_tag = |error: &ValidationError<'_>| {
        matches!(error.kind(), ValidationErrorKind::Constant { .. })
            .then(|| error.instance_path().to_string())?
            .strip_prefix(union)?
            .strip_prefix('/')
            .filter(|field| !field.contains('/'))
            .map(|field| field.replace("~1", "/").replace("~0", "~"))
    };
    let tags: Vec<String> = context.iter().flatten().filter_map(refused_tag).collect();
    let mut open = context.iter().filter(|errors| {
        !errors
            .iter()
            .any(|error| refused_tag(error).is_some() || wrong_type(error, union))
    });
    let variant = open.next()?;
    // A variant that does not know the tag was not selected by it, nor was
    // a union at the same place, whose own variants may refuse the tag.
    let unknown_tag = variant.iter().any(|error| match error.kind() {
        ValidationErrorKind::AdditionalProperties { unexpected } => {
            unexpected.iter().any(|field| tags.contains(field))
        }
        ValidationErrorKind::AnyOf { .. } | ValidationErrorKind::OneOfNotValid { .. } => {
            error.instance_path().to_string() == union
        }
        _ => false,
    });
    if tags.is_empty() || unknown_tag || variant.is_empty() || open.next().is_some() {
        return None;
    }
    Some(variant)
}

/// Names the fields the value lacks when that is every variant's only problem:
/// the one they all require, or each variant's own set.
fn missing_fields(
    context: &[&Vec<ValidationError<'_>>],
    union: &str,
    path: &str,
) -> Option<ArgumentError> {
    let variants = context
        .iter()
        .map(|errors| {
            errors
                .iter()
                .map(|error| match error.kind() {
                    ValidationErrorKind::Required { property }
                        if error.instance_path().to_string() == union =>
                    {
                        property.as_str()
                    }
                    _ => None,
                })
                .collect::<Option<Vec<_>>>()
        })
        .collect::<Option<Vec<_>>>()?;
    let (first, others) = variants.split_first()?;
    let message = if let Some(shared) = first
        .iter()
        .find(|field| others.iter().all(|fields| fields.contains(field)))
    {
        format!("{path}.{shared} is required")
    } else {
        let sets: Vec<_> = variants.iter().map(|fields| fields.join(" and ")).collect();
        format!("{path} requires {}", sets.join(", or "))
    };
    Some(ArgumentError::new(path, message))
}

fn union_argument(
    schema: &Value,
    instance: &Value,
    context: &[&Vec<ValidationError<'_>>],
    root: &str,
) -> Option<ArgumentError> {
    let depth = |error: &ArgumentError| {
        error
            .path
            .bytes()
            .filter(|byte| matches!(byte, b'.' | b'['))
            .count()
    };
    let failures: Vec<_> = context
        .iter()
        .flat_map(|errors| errors.iter())
        .map(|error| {
            (
                argument(schema, instance, error, root),
                matches!(
                    error.kind(),
                    ValidationErrorKind::AdditionalProperties { .. }
                ),
            )
        })
        .collect();
    let deepest = failures.iter().map(|(error, _)| depth(error)).max()?;
    let mut candidates: Vec<_> = failures
        .iter()
        .filter(|(error, _)| depth(error) == deepest)
        .collect();
    // A different object variant can forbid the same field that the intended
    // variant constrains. Preserve its actionable constraint rather than the
    // alternative's unknown-field complaint at that exact path.
    candidates.retain(|(error, extra)| {
        !extra
            || !failures
                .iter()
                .any(|(other, extra)| !extra && other.path == error.path && depth(other) == deepest)
    });
    let first = &candidates.first()?.0;
    candidates
        .iter()
        .all(|(error, _)| error == first)
        .then(|| first.clone())
}

/// Supplied fields a variant refuses as unknown, as instance pointers.
/// Refusing a field also refuses everything inside it.
type Refused = BTreeSet<String>;

/// The variants whose errors describe the value, each with the fields it
/// refuses: of those that accept the value's type, the ones that refuse no
/// supplied field another such variant knows. An older or unrelated shape
/// would otherwise blame a field the value uses correctly. Every variant, with
/// no fields, when none accepts the type.
fn fitting_variants<'a, 'i>(
    context: &'a [Vec<ValidationError<'i>>],
    union: &str,
) -> Vec<(&'a Vec<ValidationError<'i>>, Option<Refused>)> {
    let variants: Vec<_> = context
        .iter()
        .map(|errors| (errors, unknown_fields(errors, union)))
        .collect();
    let typed: Vec<&Refused> = variants
        .iter()
        .filter_map(|(_, refused)| refused.as_ref())
        .collect();
    if typed.is_empty() {
        return variants;
    }
    let fewer = |other: &Refused, fields: &Refused| {
        refuses_all(fields, other) && !refuses_all(other, fields)
    };
    let keep: Vec<bool> = variants
        .iter()
        .map(|(_, refused)| {
            refused
                .as_ref()
                .is_some_and(|fields| !typed.iter().any(|other| fewer(other, fields)))
        })
        .collect();
    variants
        .into_iter()
        .zip(keep)
        .filter_map(|(variant, keep)| keep.then_some(variant))
        .collect()
}

/// The fields a variant refuses, or `None` when it refuses the value's type
/// at `union`. A nested union refuses what the variant its tag selects
/// refuses, or else what all of its fitting variants refuse.
fn unknown_fields(errors: &[ValidationError<'_>], union: &str) -> Option<Refused> {
    let mut fields = Refused::new();
    for error in errors {
        if wrong_type(error, union) {
            return None;
        }
        let at = error.instance_path().to_string();
        match error.kind() {
            ValidationErrorKind::AdditionalProperties { unexpected } => {
                fields.extend(
                    unexpected.iter().map(|field| {
                        format!("{at}/{}", field.replace('~', "~0").replace('/', "~1"))
                    }),
                );
            }
            ValidationErrorKind::AnyOf { context }
            | ValidationErrorKind::OneOfNotValid { context } => {
                let nested: Vec<Refused> = match selected_variant(context, &at) {
                    Some(variant) => unknown_fields(variant, &at).into_iter().collect(),
                    None => fitting_variants(context, &at)
                        .into_iter()
                        .filter_map(|(_, refused)| refused)
                        .collect(),
                };
                // A union at the same place whose every variant refuses the
                // type refuses it for this variant too.
                if nested.is_empty() && at == union {
                    return None;
                }
                fields.extend(
                    nested
                        .iter()
                        .flatten()
                        .filter(|field| nested.iter().all(|set| refuses(set, field)))
                        .cloned(),
                );
            }
            _ => {}
        }
    }
    Some(fields)
}

/// Whether `fields` refuses `field`, itself or a field that contains it.
fn refuses(fields: &Refused, field: &str) -> bool {
    fields.iter().any(|refused| {
        field
            .strip_prefix(refused.as_str())
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    })
}

/// Whether `fields` refuses every field in `other`.
fn refuses_all(fields: &Refused, other: &Refused) -> bool {
    other.iter().all(|field| refuses(fields, field))
}

/// Whether `error` refuses the type of the value at `union` itself: a type
/// error, or a constant or enum none of whose values has that type.
fn wrong_type(error: &ValidationError<'_>, union: &str) -> bool {
    if error.instance_path().to_string() != union {
        return false;
    }
    let same_type = |value: &Value| {
        std::mem::discriminant(value) == std::mem::discriminant(error.instance().as_ref())
    };
    match error.kind() {
        ValidationErrorKind::Type { .. } => true,
        ValidationErrorKind::Constant { expected_value } => !same_type(expected_value),
        ValidationErrorKind::Enum { options } => !options
            .as_array()
            .is_some_and(|options| options.iter().any(same_type)),
        _ => false,
    }
}

fn location<'a>(instance: &'a Value, pointer: &str, root: &str) -> (String, &'a Value) {
    let mut path = root.to_owned();
    let mut cursor = instance;
    for segment in pointer.split('/').skip(1) {
        let segment = segment.replace("~1", "/").replace("~0", "~");
        if cursor.is_array() {
            path.push('[');
            path.push_str(&segment);
            path.push(']');
            cursor = segment
                .parse::<usize>()
                .ok()
                .and_then(|index| cursor.get(index))
                .unwrap_or(&Value::Null);
        } else {
            path.push('.');
            path.push_str(&segment);
            cursor = cursor.get(&segment).unwrap_or(&Value::Null);
        }
    }
    (path, cursor)
}

pub(super) fn is_uuid(text: &str) -> bool {
    text.split('-').zip([8, 4, 4, 4, 12]).all(|(group, size)| {
        group.len() == size && group.bytes().all(|byte| byte.is_ascii_hexdigit())
    }) && text.len() == 36
}
