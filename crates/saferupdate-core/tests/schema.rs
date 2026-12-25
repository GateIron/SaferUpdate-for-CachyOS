// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The schemas in the repository, the plan's and the last run's, are the
//! ones their types generate. After changing them, regenerate them with
//! `SAFERUPDATE_WRITE_SCHEMA=1 cargo test --test schema`.

use saferupdate_core::plan::Plan;
use saferupdate_core::record::LastRun;
use schemars::generate::SchemaSettings;
use schemars::transform::RecursiveTransform;
use schemars::{JsonSchema, Schema};
use std::{env, fs};

const COMMITTED: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../schema/plan.schema.json");

#[test]
fn committed_schemas_are_the_generated_ones() {
    assert_generated::<Plan>("plan.schema.json");
    assert_generated::<LastRun>("last-run.schema.json");
}

fn assert_generated<T: JsonSchema>(file: &str) {
    let path = format!("{}/../../schema/{file}", env!("CARGO_MANIFEST_DIR"));
    let schema = SchemaSettings::draft2020_12()
        .with_transform(RecursiveTransform(unwrap_description))
        .into_generator()
        .into_root_schema_for::<T>();
    let mut generated = serde_json::to_string_pretty(&schema).expect("the schema serializes");
    generated.push('\n');

    if env::var_os("SAFERUPDATE_WRITE_SCHEMA").is_some() {
        fs::write(&path, &generated).expect("the schema is written");
    }
    let committed = fs::read_to_string(&path).unwrap_or_default();
    assert!(
        committed == generated,
        "schema/{file} is out of date: regenerate it with \
         SAFERUPDATE_WRITE_SCHEMA=1 cargo test --test schema"
    );
}

/// What the plan adds keeps the format's version: a plan written before
/// boot packages could install from the archive, foreign packages were
/// listed, or warnings were kept, still follows the schema and still reads.
#[test]
fn a_plan_without_the_later_lists_still_follows_the_schema() {
    let committed = fs::read_to_string(COMMITTED).expect("the schema is committed");
    let schema: serde_json::Value = serde_json::from_str(&committed).expect("the schema is JSON");
    let validator = jsonschema::validator_for(&schema).expect("the schema is a valid schema");
    let earlier = serde_json::json!({
        "format_version": 1,
        "created": 1_766_100_000,
        "download_size": 0,
        "packages": [],
    });

    assert!(validator.is_valid(&earlier));
    let read: Plan = serde_json::from_value(earlier).expect("the plan reads");
    assert_eq!(read.warnings(), &[] as &[String]);
}

/// Joins a description's lines, which are only where its doc comment wraps.
fn unwrap_description(schema: &mut Schema) {
    if let Some(serde_json::Value::String(description)) = schema.get_mut("description") {
        *description = description.replace('\n', " ");
    }
}
