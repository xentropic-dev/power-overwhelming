#![cfg(any(target_arch = "wasm32", test))]

use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd, html};
use std::{collections::HashMap, iter};

#[cfg(target_arch = "wasm32")]
mod guest;

fn render_body(markdown: &str, output: &mut String) {
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_STRIKETHROUGH;
    let mut parser = Parser::new_ext(markdown, options);
    let mut pending = Vec::new().into_iter();
    let mut heading_ids = HashMap::new();
    let events = iter::from_fn(|| {
        let event = pending.next().or_else(|| parser.next())?;
        Some(match event {
            Event::Html(text) | Event::InlineHtml(text) => Event::Text(text),
            Event::Start(Tag::Heading { level, .. }) => {
                let mut heading = Vec::new();
                for event in parser.by_ref() {
                    let end = matches!(event, Event::End(TagEnd::Heading(_)));
                    heading.push(event);
                    if end {
                        break;
                    }
                }
                let id = heading_id(&heading, &mut heading_ids);
                pending = heading.into_iter();
                Event::Start(Tag::Heading {
                    level,
                    id: Some(id.into()),
                    classes: Vec::new(),
                    attrs: Vec::new(),
                })
            }
            // Footnote labels and heading IDs share the HTML fragment namespace.
            Event::FootnoteReference(label) => {
                Event::FootnoteReference(format!("fn:{label}").into())
            }
            Event::Start(Tag::FootnoteDefinition(label)) => {
                Event::Start(Tag::FootnoteDefinition(format!("fn:{label}").into()))
            }
            other => other,
        })
    });
    html::push_html(output, events);
}

fn heading_id(events: &[Event<'_>], ids: &mut HashMap<String, usize>) -> String {
    let mut slug = String::new();
    for event in events {
        match event {
            Event::Text(text) | Event::Code(text) => {
                for c in text.chars() {
                    if c.is_alphanumeric() || matches!(c, '-' | '_') {
                        slug.extend(c.to_lowercase());
                    } else if c.is_whitespace() {
                        slug.push('-');
                    }
                }
            }
            Event::SoftBreak | Event::HardBreak => slug.push('-'),
            _ => {}
        }
    }
    if slug.is_empty() {
        slug.push_str("heading");
    }

    let next = ids.entry(slug.clone()).or_default();
    if *next == 0 {
        *next = 1;
        return slug;
    }
    let mut suffix = *next;
    loop {
        let candidate = format!("{slug}-{suffix}");
        suffix += 1;
        if let std::collections::hash_map::Entry::Vacant(entry) = ids.entry(candidate.clone()) {
            entry.insert(1);
            ids.insert(slug, suffix);
            return candidate;
        }
    }
}

#[cfg(target_arch = "wasm32")]
fn document(markdown: &str, palette: &power_plugin::types::Palette) -> String {
    let scheme = if palette.dark { "dark" } else { "light" };
    let [foreground, background, surface, border, link, accent] = [
        palette.foreground,
        palette.background,
        palette.surface,
        palette.border,
        palette.link,
        palette.accent,
    ]
    .map(|rgb| rgb & 0xff_ffff);
    let mut document = format!(
        r#"<!doctype html><html><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; img-src 'self' http: https:; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'">
<style>
:root {{
    color-scheme: {scheme};
    color: #{foreground:06x};
    background: #{background:06x};
    --surface: #{surface:06x};
    --border: #{border:06x};
    --link: #{link:06x};
    --accent: #{accent:06x};
}}
{}
</style></head><body><main>
"#,
        include_str!("preview.css"),
    );
    render_body(markdown, &mut document);
    document.push_str("</main></body></html>");
    document
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_extensions_and_relative_urls() {
        let mut html = String::new();
        render_body(
            "A ~~change~~ with a note[^note].\n\n[^note]: A footnote.\n\n- [x] Done\n\n\
             | A | B |\n| --- | --- |\n| 1 | 2 |\n\n\
             [Guide](power-bar.md#power-bar) ![Screenshot](screenshots/power-bar.png)\n\n\
             ```lua\nprint(1)\n```",
            &mut html,
        );
        for expected in [
            "<del>change</del>",
            "href=\"#fn:note\"",
            "id=\"fn:note\"",
            "type=\"checkbox\"",
            "<table>",
            "href=\"power-bar.md#power-bar\"",
            "src=\"screenshots/power-bar.png\"",
            "<pre><code class=\"language-lua\">",
        ] {
            assert!(html.contains(expected), "Missing {expected} in {html}");
        }
    }

    #[test]
    fn generates_unique_heading_fragments_and_escapes_raw_html() {
        let mut html = String::new();
        render_body(
            "# A *café* with `code`\n\n# Repeat-1\n\n# Repeat\n\n# Repeat\n\n\
             # !!!\n\nInline <b>plain</b>.\n\n<script>alert(1)</script>\n",
            &mut html,
        );
        for expected in [
            "id=\"a-café-with-code\"",
            "id=\"repeat-1\"",
            "id=\"repeat\"",
            "id=\"repeat-2\"",
            "id=\"heading\"",
            "&lt;b&gt;plain&lt;/b&gt;",
            "&lt;script&gt;alert(1)&lt;/script&gt;",
        ] {
            assert!(html.contains(expected), "Missing {expected} in {html}");
        }
    }
}
