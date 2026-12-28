//! Whether arguments fit a schema, and what is wrong with those that do not.

use jsonschema::{Draft, Validator};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fmt::Write;

/// How many errors a model gets to see.
const MOST: usize = 8;
/// And of how many values: an error for each variant and each item of a long list is a lot of memory.
const MOST_VALUES: usize = 1000;

/// The schema twice. Whether something fits is known quickly. What is wrong with it is not: for each variant of an enum,
/// the validator lists all errors in it, so that for one that has itself inside, such as a filter with filters, there are
/// several times as many for each level. So the errors come from a schema that goes round only once.
pub(crate) struct Arguments {
    all: Validator,
    once: Validator,
}

impl Arguments {
    pub fn new(schema: &Value) -> Result<Arguments, String> {
        let build = |it: &Value| {
            let options = jsonschema::options().with_draft(Draft::Draft202012);
            options.build(it).map_err(|it| it.to_string())
        };
        Ok(Arguments { all: build(schema)?, once: build(&once(schema))? })
    }

    /// What is wrong with the arguments, for the model, which can try again. It has no value in it: they can be long.
    pub fn check(&self, arguments: &Value, max_depth: usize) -> Result<(), String> {
        if depth(arguments) > max_depth {
            return Err(format!("The arguments are not valid: they are more than {max_depth} levels deep."));
        }
        if self.all.is_valid(arguments) {
            return Ok(());
        }
        let mut text = "The arguments are not valid.".to_string();
        if count(arguments, MOST_VALUES + 1) > MOST_VALUES {
            text.push_str("\nThere are too many values in them to say what is wrong. Try with fewer.");
            return Err(text);
        }
        let mut is_known = false;
        for error in self.once.iter_errors(arguments).take(MOST) {
            is_known = true;
            let mut line = format!("\n{}: {}", error.instance_path(), error.masked());
            if let Some((end, _)) = line.char_indices().nth(300) {
                line.truncate(end);
            }
            let _ = text.write_str(&line);
        }
        if !is_known {
            text.push_str("\nWhat is wrong is further inside, in a part that can have others of its kind in it.");
        }
        Err(text)
    }
}

/// How many levels of objects and lists there are.
fn depth(value: &Value) -> usize {
    let mut most = 0;
    let mut left = vec![(value, 0)];
    while let Some((it, above)) = left.pop() {
        let here = above + usize::from(it.is_object() || it.is_array());
        most = most.max(here);
        match it {
            Value::Object(it) => left.extend(it.values().map(|it| (it, here))),
            Value::Array(it) => left.extend(it.iter().map(|it| (it, here))),
            _ => {}
        }
    }
    most
}

/// How many values are in it, or that there are as many as `most`.
fn count(value: &Value, most: usize) -> usize {
    let mut all = 0;
    let mut left = vec![value];
    while let Some(it) = left.pop()
        && all < most
    {
        all += 1;
        match it {
            Value::Object(it) => left.extend(it.values().take(most)),
            Value::Array(it) => left.extend(it.iter().take(most)),
            _ => {}
        }
    }
    all
}

/// The schema with `true` for each part that leads back to where it is.
fn once(schema: &Value) -> Value {
    let mut all = schema.clone();
    let definitions = all.as_object_mut().and_then(|it| it.remove("$defs"));
    let Some(Value::Object(mut definitions)) = definitions else {
        cut(&mut all, &|_| false);
        return all;
    };
    let mut next: HashMap<String, Vec<String>> = HashMap::new();
    for (name, it) in &definitions {
        let mut to = Vec::new();
        references(it, &mut to);
        next.insert(format!("#/$defs/{name}"), to);
    }
    let mut to = Vec::new();
    references(&all, &mut to);
    next.insert("#".into(), to);

    let leads = |from: &str, to: &str| {
        let (mut seen, mut left) = (HashSet::new(), vec![from]);
        while let Some(it) = left.pop() {
            if it == to {
                return true;
            }
            if seen.insert(it) {
                left.extend(next.get(it).into_iter().flatten().map(String::as_str));
            }
        }
        false
    };
    // One to a place that this does not know stands for anything too.
    for (name, it) in &mut definitions {
        let here = format!("#/$defs/{name}");
        cut(it, &|to| next.contains_key(to) && !leads(to, &here));
    }
    cut(&mut all, &|to| next.contains_key(to) && !leads(to, "#"));
    all["$defs"] = Value::Object(definitions);
    all
}

/// Where the references in a schema go.
fn references(schema: &Value, to: &mut Vec<String>) {
    match schema {
        Value::Object(all) => {
            for (name, it) in all {
                match it {
                    Value::String(target) if name == "$ref" => to.push(target.clone()),
                    it => references(it, to),
                }
            }
        }
        Value::Array(all) => all.iter().for_each(|it| references(it, to)),
        _ => {}
    }
}

/// Takes all references out but these.
fn cut(schema: &mut Value, stays: &dyn Fn(&str) -> bool) {
    match schema {
        Value::Object(all) => {
            all.retain(|name, it| match (name.as_str(), it.as_str()) {
                ("$ref", Some(target)) => stays(target),
                ("$dynamicRef", Some(_)) => false,
                _ => true,
            });
            all.values_mut().for_each(|it| cut(it, stays));
        }
        Value::Array(all) => all.iter_mut().for_each(|it| cut(it, stays)),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_schema_goes_round_once() {
        let schema = json!({
            "properties": { "a": { "$ref": "#/$defs/a" }, "me": { "$ref": "#" }, "x": { "$ref": "#/properties/a" } },
            "$defs": {
                "a": { "items": { "$ref": "#/$defs/b" } },
                "b": { "anyOf": [{ "$ref": "#/$defs/a", "title": "t" }, { "$ref": "#/$defs/c" }] },
                "c": { "type": "string", "$dynamicRef": "#it" },
            },
        });
        let expected = json!({
            "properties": { "a": { "$ref": "#/$defs/a" }, "me": {}, "x": {} },
            "$defs": {
                "a": { "items": {} },
                "b": { "anyOf": [{ "title": "t" }, { "$ref": "#/$defs/c" }] },
                "c": { "type": "string" },
            },
        });
        assert_eq!(once(&schema), expected);
        let schema = json!({ "properties": { "me": { "$ref": "#" } } });
        assert_eq!(once(&schema), json!({ "properties": { "me": {} } }));
    }
}
