//! Product validation and browser schema integration checks.
pub(crate) use canonic_testrun_foundation::schema::*;
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    #[test]
    fn tagged_unions_nullable_values_and_uuid_references_validate_before_dispatch() {
        let schema = crate::browser::contract::schemas();
        for request in [
            json!({"operation":"context_list"}),
            json!({"operation":"context_create"}),
            json!({"operation":"page_create","context":{"connectionId":uuid::Uuid::new_v4(),"id":uuid::Uuid::new_v4(),"generation":uuid::Uuid::new_v4()}}),
        ] {
            validate(&schema["request"], &request).unwrap();
        }
        for request in [
            json!({"operation":"context_list","unknown":true}),
            json!({"operation":"page_create","context":{}}),
            json!({"operation":"handle_dispose","handle":{"connectionId":"wrong","id":"wrong","generation":"wrong"}}),
        ] {
            assert!(validate(&schema["request"], &request).is_err());
        }
        let nullable = json!({"type":["string","null"]});
        assert!(validate(&nullable, &Value::Null).is_ok());
        assert!(validate(&nullable, &json!(5)).is_err());
    }
}
