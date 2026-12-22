//! A page to read the document. All of it is text from the document, escaped.

use serde_json::Value;
use std::fmt::Write;

/// No script, and nothing from elsewhere.
pub(crate) const POLICY: &str = "default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'; \
     frame-ancestors 'none'";

const STYLE: &str = "body{font:16px/1.5 system-ui,sans-serif;max-width:60rem;margin:2rem auto;padding:0 1rem;\
color:#1c1e21;background:#fff}details{border:1px solid #ccd0d5;border-radius:6px;margin:.5rem 0;padding:.5rem .8rem}\
summary{cursor:pointer}code,pre{font:14px/1.45 ui-monospace,monospace}pre{overflow:auto;background:#f3f4f6;\
padding:.7rem;border-radius:6px}table{border-collapse:collapse}td,th{text-align:left;vertical-align:top;\
padding:.25rem .8rem .25rem 0}p{white-space:pre-wrap}@media(prefers-color-scheme:dark){body{color:#e4e6eb;\
background:#18191a}pre{background:#242526}details{border-color:#3a3b3c}}";

struct Text<'a>(&'a str);

impl std::fmt::Display for Text<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for letter in self.0.chars() {
            match letter {
                '&' => f.write_str("&amp;")?,
                '<' => f.write_str("&lt;")?,
                '>' => f.write_str("&gt;")?,
                '"' => f.write_str("&quot;")?,
                '\'' => f.write_str("&#39;")?,
                it => f.write_char(it)?,
            }
        }
        Ok(())
    }
}

fn text(value: &Value) -> Text<'_> {
    Text(value.as_str().unwrap_or(""))
}

pub(crate) fn page(document: &Value) -> String {
    let mut out = String::new();
    write(&mut out, document).expect("a string takes all");
    out
}

fn write(out: &mut String, document: &Value) -> std::fmt::Result {
    let info = &document["info"];
    let title = text(&info["title"]);
    write!(out, "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>{title}</title>")?;
    write!(out, "<meta name=\"viewport\" content=\"width=device-width\"><style>{STYLE}</style></head><body>")?;
    write!(out, "<h1>{title}</h1><p>Version {}</p>", text(&info["version"]))?;
    paragraph(out, &info["description"])?;
    for (path, methods) in document["paths"].as_object().into_iter().flatten() {
        for (method, it) in methods.as_object().into_iter().flatten() {
            let method = method.to_ascii_uppercase();
            write!(out, "<details><summary><code><b>{}</b> {}</code> ", Text(&method), Text(path))?;
            write!(out, "{}</summary>", text(&it["summary"]))?;
            paragraph(out, &it["description"])?;
            for needed in it["security"].as_array().into_iter().flatten() {
                write!(out, "<p>Needs:</p>")?;
                json(out, needed)?;
            }
            if let Some(all) = it["parameters"].as_array() {
                write!(out, "<h4>Parameters</h4><table>")?;
                for it in all {
                    let needed = if it["required"] == true { "required" } else { "optional" };
                    write!(out, "<tr><th><code>{}</code></th>", text(&it["name"]))?;
                    write!(out, "<td>{}, {needed}</td><td>{}</td><td>", text(&it["in"]), text(&it["description"]))?;
                    write!(out, "<code>{}</code></td></tr>", Text(&it["schema"].to_string()))?;
                }
                write!(out, "</table>")?;
            }
            if !it["requestBody"].is_null() {
                write!(out, "<h4>Body</h4>")?;
                content(out, &it["requestBody"])?;
            }
            for (status, it) in it["responses"].as_object().into_iter().flatten() {
                write!(out, "<h4>Answer {}: {}</h4>", Text(status), text(&it["description"]))?;
                content(out, it)?;
            }
            write!(out, "</details>")?;
        }
    }
    write!(out, "<h2>Schemas</h2>")?;
    for (name, schema) in document["components"]["schemas"].as_object().into_iter().flatten() {
        write!(out, "<details><summary><code>{}</code></summary>", Text(name))?;
        json(out, schema)?;
        write!(out, "</details>")?;
    }
    write!(out, "</body></html>")
}

fn paragraph(out: &mut String, value: &Value) -> std::fmt::Result {
    if value.is_string() { write!(out, "<p>{}</p>", text(value)) } else { Ok(()) }
}

fn content(out: &mut String, of: &Value) -> std::fmt::Result {
    for (kind, it) in of["content"].as_object().into_iter().flatten() {
        write!(out, "<p><code>{}</code></p>", Text(kind))?;
        json(out, &it["schema"])?;
    }
    Ok(())
}

fn json(out: &mut String, value: &Value) -> std::fmt::Result {
    write!(out, "<pre>{}</pre>", Text(&format!("{value:#}")))
}
