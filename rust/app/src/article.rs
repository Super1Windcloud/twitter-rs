use std::cmp::Reverse;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::LazyLock;

use fancy_regex::Regex as FancyRegex;
use regex::{Captures, Regex};
use serde_json::{Value, json};
use sha1::{Digest, Sha1};

use crate::parser::{array, nonempty};

static CODE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"`([^`]+)`").expect("code regex"));
static CODE_TOKEN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\x00CODE(\d+)\x00").expect("code token regex"));
static BOLD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\*\*([^\s*](?:[^*]*[^\s*])?)\*\*").expect("bold regex"));
static ITALIC: LazyLock<FancyRegex> = LazyLock::new(|| {
    FancyRegex::new(r"(?<!\*)\*([^\s*](?:[^*]*[^\s*])?)\*(?!\*)").expect("italic regex")
});
static ORDERED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\d+\.\s+(.+)$").expect("ordered list regex"));

#[derive(Default)]
struct Draft {
    blocks: Vec<Value>,
    entities: Vec<Value>,
}

impl Draft {
    fn block_key(text: &str, index: usize) -> String {
        let digest = Sha1::digest(format!("{text}:{index}"));
        format!("{:02x}{:02x}{:x}", digest[0], digest[1], digest[2] >> 4)
    }

    fn push_block(&mut self, kind: &str, text: &str, seed: &str, ranges: Vec<Value>) {
        self.blocks.push(json!({
            "data": {},
            "text": text,
            "key": Self::block_key(seed, self.blocks.len()),
            "type": kind,
            "entity_ranges": ranges,
            "inline_style_ranges": [],
        }));
    }

    fn push_entity(&mut self, kind: &str, mutability: &str, data: Value) -> usize {
        let index = self.entities.len();
        self.entities.push(json!({
            "key": index.to_string(),
            "value": {"data": data, "type": kind, "mutability": mutability},
        }));
        index
    }

    fn push_atomic(&mut self, kind: &str, mutability: &str, data: Value, seed: &str) {
        let key = self.push_entity(kind, mutability, data);
        self.push_block(
            "atomic",
            " ",
            seed,
            vec![json!({"key": key, "offset": 0, "length": 1})],
        );
    }
}

fn balanced_link_end(text: &str, offset: usize) -> Option<usize> {
    let mut depth = 1;
    for (index, ch) in text[offset..].char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(offset + index);
                }
            }
            '\r' | '\n' => return None,
            _ => {}
        }
    }
    None
}

fn inline_text(input: &str, draft: &mut Draft) -> (String, Vec<Value>) {
    let mut code_spans = Vec::new();
    let protected = CODE.replace_all(input, |captures: &Captures<'_>| {
        let index = code_spans.len();
        if let Some(span) = captures.get(1) {
            code_spans.push(span.as_str().to_owned());
        }
        format!("\0CODE{index}\0")
    });
    let bold_stripped = BOLD.replace_all(&protected, "$1");
    let protected = ITALIC
        .try_replacen(&bold_stripped, 0, "$1")
        .unwrap_or_else(|_| bold_stripped.clone());
    let mut ranges = Vec::new();
    let mut output = String::new();
    let mut offset = 0;
    let mut cursor = 0;

    let restore_code = |segment: &str| {
        CODE_TOKEN
            .replace_all(segment, |captures: &Captures<'_>| {
                captures[1]
                    .parse::<usize>()
                    .ok()
                    .and_then(|index| code_spans.get(index))
                    .map(String::as_str)
                    .unwrap_or(&captures[0])
                    .to_owned()
            })
            .into_owned()
    };

    while let Some(bracket) = protected[offset..].find('[') {
        let start = offset + bracket;
        offset = start + 1;
        if start > 0 && protected.as_bytes()[start - 1] == b'!' {
            continue;
        }
        let Some(end) = protected[offset..].find(']').map(|end| end + offset) else {
            break;
        };
        if protected.as_bytes().get(end + 1) != Some(&b'(') {
            continue;
        }
        let url_start = end + 2;
        let Some(url_end) = balanced_link_end(&protected, url_start) else {
            continue;
        };
        let label = &protected[offset..end];
        let url = protected[url_start..url_end].trim();
        offset = url_end + 1;
        if label.is_empty() || url.is_empty() {
            continue;
        }
        output.push_str(&restore_code(&protected[cursor..start]));
        let label = restore_code(label);
        let label_offset = output.encode_utf16().count();
        let key = draft.push_entity("LINK", "Mutable", json!({"url": restore_code(url)}));
        ranges.push(
            json!({"key": key, "offset": label_offset, "length": label.encode_utf16().count()}),
        );
        output.push_str(&label);
        cursor = offset;
    }
    output.push_str(&restore_code(&protected[cursor..]));
    (output, ranges)
}

fn draft_from_markdown(markdown: &str) -> Draft {
    let mut draft = Draft::default();
    let mut lines = markdown.lines();
    while let Some(line) = lines.next() {
        let stripped = line.trim();
        if stripped.is_empty() {
            continue;
        }
        let is_fence = stripped.strip_prefix("```").is_some_and(|language| {
            language
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || "_+-".contains(ch))
        });
        if is_fence {
            let code = lines
                .by_ref()
                .map(str::trim_end)
                .take_while(|line| line.trim() != "```")
                .collect::<Vec<_>>()
                .join("\n");
            let fenced = format!("{stripped}\n{code}\n```");
            draft.push_atomic("MARKDOWN", "Mutable", json!({"markdown": fenced}), &fenced);
            continue;
        }
        if stripped == "---" {
            draft.push_atomic("DIVIDER", "Immutable", json!({}), stripped);
            continue;
        }
        let block = [
            ("### ", "header-three"),
            ("## ", "header-two"),
            ("# ", "header-one"),
            ("> ", "blockquote"),
            ("- ", "unordered-list-item"),
            ("* ", "unordered-list-item"),
        ]
        .iter()
        .find_map(|(prefix, kind)| stripped.strip_prefix(prefix).map(|text| (*kind, text)))
        .or_else(|| {
            let captures = ORDERED.captures(stripped)?;
            Some(("ordered-list-item", captures.get(1)?.as_str()))
        });
        let (kind, text) = block.unwrap_or(("unstyled", stripped));
        let (text, ranges) = inline_text(text.trim(), &mut draft);
        draft.push_block(kind, &text, &text, ranges);
    }
    if draft.blocks.is_empty() {
        draft.push_block("unstyled", "", "", Vec::new());
    }
    draft
}

/// Prepare Draft.js content for the documented X v2 article-draft endpoint.
pub(crate) fn markdown_to_v2_content_state(markdown: &str) -> Value {
    let Draft {
        mut blocks,
        mut entities,
    } = draft_from_markdown(markdown);
    for block in &mut blocks {
        // The public endpoint's schema has only two heading levels.
        if block["type"] == "header-three" {
            block["type"] = json!("header-two");
        }
    }
    for entry in &mut entities {
        let entity = &mut entry["value"];
        for key in ["type", "mutability"] {
            let wire = entity[key]
                .as_str()
                .unwrap_or_default()
                .to_ascii_lowercase();
            entity[key] = json!(wire);
        }
    }
    json!({"blocks": blocks, "entities": entities})
}

fn entries(value: &Value) -> impl Iterator<Item = (&str, &Value)> {
    value
        .as_object()
        .into_iter()
        .flatten()
        .map(|(key, value)| (key.as_str(), value))
}

fn find_field<'a>(
    value: &'a Value,
    keys: &[&str],
    test: impl Fn(&str) -> bool + Copy,
) -> Option<&'a str> {
    keys.iter()
        .find_map(|key| {
            value[key]
                .as_str()
                .map(str::trim)
                .filter(|text| !text.is_empty() && test(text))
        })
        .or_else(|| {
            entries(value)
                .map(|(_, value)| value)
                .chain(array(value))
                .find_map(|value| find_field(value, keys, test))
        })
}

fn image_url(value: &Value) -> Option<&str> {
    find_field(
        value,
        &[
            "original_img_url",
            "originalImgUrl",
            "original_url",
            "originalUrl",
            "media_url_https",
            "mediaUrlHttps",
            "media_url",
            "mediaUrl",
            "url",
            "src",
            "uri",
        ],
        |text| {
            let lower = text.to_ascii_lowercase();
            lower.starts_with("https://pbs.twimg.com/")
                || [".jpg", ".jpeg", ".png", ".gif", ".webp"]
                    .iter()
                    .any(|ext| {
                        lower.ends_with(ext)
                            || lower
                                .split('?')
                                .next()
                                .is_some_and(|path| path.ends_with(ext))
                    })
        },
    )
}

fn image_caption(value: &Value) -> &str {
    find_field(
        value,
        &["caption", "alt", "alt_text", "altText", "title", "name"],
        |_| true,
    )
    .unwrap_or_default()
}

fn key_string(value: &Value) -> Option<String> {
    match value {
        Value::String(key) => Some(key.clone()),
        Value::Number(key) => Some(key.to_string()),
        _ => None,
    }
}

fn entity_map(entity_source: &Value) -> HashMap<String, &Value> {
    if let Some(object) = entity_source.as_object() {
        return object
            .iter()
            .map(|(key, value)| (key.clone(), value))
            .collect();
    }
    array(entity_source)
        .iter()
        .filter_map(|entry| {
            let key = key_string(&entry["key"])?;
            let value = &entry["value"];
            (!value.is_null()).then_some((key, value))
        })
        .collect()
}

fn field_array<'a>(value: &'a Value, camel_case: &str, snake_case: &str) -> &'a [Value] {
    array(value.get(camel_case).unwrap_or(&value[snake_case]))
}

fn block_entities<'a>(
    block: &'a Value,
    entities: &'a HashMap<String, &'a Value>,
) -> impl Iterator<Item = (&'a Value, &'a Value)> {
    field_array(block, "entityRanges", "entity_ranges")
        .iter()
        .filter_map(|range| {
            let key = key_string(&range["key"])?;
            let entity = entities.get(&key)?;
            Some((range, *entity))
        })
}

fn media_urls(article: &Value) -> HashMap<&str, &str> {
    let mut images = HashMap::new();
    for media in std::iter::once(&article["cover_media"]).chain(array(&article["media_entities"])) {
        let Some(url) = image_url(&media["media_info"]).or_else(|| image_url(media)) else {
            continue;
        };
        for id_field in ["media_id", "media_key", "id"] {
            if let Some(id) = nonempty(&media[id_field]) {
                images.insert(id, url);
            }
        }
    }
    images
}

fn render_atomic(
    block: &Value,
    entities: &HashMap<String, &Value>,
    media: &HashMap<&str, &str>,
    expanded_media: &HashMap<&str, &Value>,
    parts: &mut Vec<String>,
) {
    for (_, entity) in block_entities(block, entities) {
        let data = &entity["data"];
        match entity["type"]
            .as_str()
            .unwrap_or_default()
            .to_ascii_uppercase()
            .as_str()
        {
            "MARKDOWN" => {
                if let Some(markdown) = data["markdown"]
                    .as_str()
                    .map(str::trim)
                    .filter(|markdown| !markdown.is_empty())
                {
                    parts.push(markdown.to_owned());
                }
            }
            "DIVIDER" => parts.push("---".to_owned()),
            "TWEET" | "POST" => {
                if let Some(id) = nonempty(&data["tweetId"]).or_else(|| nonempty(&data["post_id"]))
                {
                    parts.push(format!("> [Embedded Tweet](https://x.com/i/status/{id})"));
                }
            }
            _ => {}
        }
    }
    for (_, entity) in block_entities(block, entities) {
        let media_items = field_array(&entity["data"], "mediaItems", "media_items");
        let url = image_url(entity).or_else(|| {
            media_items.iter().find_map(|item| {
                let id = ["mediaId", "media_id", "mediaKey", "media_key"]
                    .iter()
                    .find_map(|key| nonempty(&item[*key]))?;
                media.get(id).copied().or_else(|| {
                    // Expanded v2 images use media keys, while article blocks may hold a bare ID.
                    expanded_media
                        .get(id)
                        .or_else(|| {
                            expanded_media.iter().find_map(|(key, value)| {
                                let suffix = key.split_once('_')?.1;
                                (suffix == id && value["type"] == "photo").then_some(value)
                            })
                        })
                        .and_then(|value| image_url(value))
                })
            })
        });
        if let Some(url) = url {
            parts.push(format!("![{}]({url})", image_caption(entity)));
        }
    }
}

fn offset_map(text: &str) -> HashMap<usize, usize> {
    let mut offsets = HashMap::from([(0, 0)]);
    let mut offset = 0;
    for (index, ch) in text.char_indices() {
        offset += ch.len_utf16();
        offsets.insert(offset, index + ch.len_utf8());
    }
    offsets
}

fn style_range(wire: &Value, offsets: &HashMap<usize, usize>) -> Option<Range<usize>> {
    let offset = usize::try_from(wire["offset"].as_u64()?).ok()?;
    let length = usize::try_from(wire["length"].as_u64()?).ok()?;
    let start = *offsets.get(&offset)?;
    let end = *offsets.get(&offset.checked_add(length)?)?;
    (start != end).then_some(start..end)
}

fn render_inline(block: &Value, entities: &HashMap<String, &Value>) -> String {
    let text = block["text"].as_str().unwrap_or_default();
    let offsets = offset_map(text);
    let mut candidates = Vec::new();
    for (range, entity) in block_entities(block, entities) {
        let kind = entity["type"].as_str().unwrap_or_default();
        if !kind.eq_ignore_ascii_case("LINK") {
            continue;
        }
        let Some(bounds) = style_range(range, &offsets) else {
            continue;
        };
        let Some(url) = entity["data"]["url"]
            .as_str()
            .map(str::trim)
            .filter(|url| !url.is_empty())
        else {
            continue;
        };
        let label = text[bounds.clone()].replace('[', "\\[").replace(']', "\\]");
        let url = url.replace(')', "%29");
        candidates.push((0, bounds, format!("[{label}]({url})")));
    }
    for style in field_array(block, "inlineStyleRanges", "inline_style_ranges") {
        let Some(bounds) = style_range(style, &offsets) else {
            continue;
        };
        let marker = match style["style"]
            .as_str()
            .unwrap_or_default()
            .to_ascii_uppercase()
            .as_str()
        {
            "BOLD" => "**",
            "ITALIC" => "*",
            "CODE" => "`",
            "STRIKETHROUGH" => "~~",
            _ => continue,
        };
        let segment = &text[bounds.clone()];
        candidates.push((1, bounds, format!("{marker}{segment}{marker}")));
    }
    candidates.sort_by_key(|(priority, range, _)| (*priority, range.start, Reverse(range.len())));
    let mut accepted: Vec<(Range<usize>, String)> = Vec::new();
    for (_, range, replacement) in candidates {
        if accepted
            .iter()
            .all(|(other, _)| range.end <= other.start || range.start >= other.end)
        {
            accepted.push((range, replacement));
        }
    }
    accepted.sort_by_key(|(range, _)| Reverse(range.start));
    let mut rendered = text.to_owned();
    for (range, replacement) in accepted {
        rendered.replace_range(range, &replacement);
    }
    rendered
}

/// Render Draft.js article data into the structured output's Markdown body.
pub(crate) fn parse<'a>(
    article: &'a Value,
    expanded_media: &HashMap<&str, &Value>,
) -> (Option<&'a str>, Option<String>) {
    let title = article["title"].as_str();
    let state = &article["content_state"];
    let entity_source = state
        .get("entityMap")
        .or_else(|| state.get("entity_map"))
        .unwrap_or(&state["entities"]);
    let entities = entity_map(entity_source);
    let media = media_urls(article);
    let mut parts = Vec::new();
    let mut ordered = 0;
    for block in array(&state["blocks"]) {
        let kind = block["type"].as_str().unwrap_or_default();
        if kind == "atomic" {
            render_atomic(block, &entities, &media, expanded_media, &mut parts);
            ordered = 0;
            continue;
        }
        let text = render_inline(block, &entities);
        if text.is_empty() {
            continue;
        }
        if kind != "ordered-list-item" {
            ordered = 0;
        }
        parts.push(match kind {
            "header-one" => format!("# {text}"),
            "header-two" => format!("## {text}"),
            "header-three" => format!("### {text}"),
            "blockquote" => format!("> {text}"),
            "unordered-list-item" => format!("- {text}"),
            "ordered-list-item" => {
                ordered += 1;
                format!("{ordered}. {text}")
            }
            "code-block" => format!("```\n{text}\n```"),
            _ => text,
        });
    }
    let rendered = if parts.is_empty() {
        article["plain_text"].as_str().map(str::to_owned)
    } else {
        Some(parts.join("\n\n"))
    };
    (title, rendered)
}

/// Format a parsed article with the CLI's title, author, and engagement metadata.
pub(crate) fn article_to_markdown(tweet: &Value) -> String {
    let title = nonempty(&tweet["articleTitle"]).unwrap_or("Twitter Article");
    let author = tweet["author"]["screenName"].as_str().unwrap_or_default();
    let name = tweet["author"]["name"].as_str().unwrap_or_default();
    let published = nonempty(&tweet["createdAt"]).unwrap_or("unknown");
    let id = tweet["id"].as_str().unwrap_or_default();
    let mut markdown = format!(
        "# {title}\n\n- Author: @{author} ({name})\n- Published: {published}\n- URL: https://x.com/{author}/status/{id}\n"
    );
    for (label, key) in [
        ("Likes", "likes"),
        ("Retweets", "retweets"),
        ("Replies", "replies"),
        ("Bookmarks", "bookmarks"),
        ("Views", "views"),
    ] {
        let count = tweet["metrics"][key].as_i64().unwrap_or_default();
        let formatted = if count >= 1_000_000 {
            format!("{:.1}M", count as f64 / 1_000_000.0)
        } else if count >= 1_000 {
            format!("{:.1}K", count as f64 / 1_000.0)
        } else {
            count.to_string()
        };
        markdown.push_str(&format!("- {label}: {formatted}\n"));
    }
    if let Some(body) = tweet["articleText"]
        .as_str()
        .map(str::trim)
        .filter(|body| !body.is_empty())
    {
        markdown.push('\n');
        markdown.push_str(body);
        markdown.push('\n');
    }
    markdown
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use serde_json::json;

    use super::{draft_from_markdown, markdown_to_v2_content_state, parse};

    #[test]
    fn draft_preserves_keys_code_urls_and_utf16_ranges() {
        let draft = draft_from_markdown(
            "### Heading\n\n🙂 **Read** [docs](https://example.com/(x)) and `[code](path)`\n---\n```rs\nfn main() {}\n```",
        );
        assert_eq!(draft.blocks[0]["type"], "header-three");
        assert_eq!(draft.blocks[1]["text"], "🙂 Read docs and [code](path)");
        assert_eq!(
            draft.blocks[1]["entity_ranges"],
            json!([{"key":0,"offset":8,"length":4}])
        );
        assert_eq!(
            draft.entities[0]["value"]["data"]["url"],
            "https://example.com/(x)"
        );
        assert_eq!(draft.entities[1]["value"]["type"], "DIVIDER");
        assert_eq!(
            draft.entities[2]["value"]["data"]["markdown"],
            "```rs\nfn main() {}\n```"
        );
        assert_eq!(draft_from_markdown("").blocks[0]["key"], "48583");
        let content =
            markdown_to_v2_content_state("### Heading\n[example](https://example.com)\n---");
        assert_eq!(content["blocks"][0]["type"], "header-two");
        assert_eq!(content["entities"][0]["value"]["type"], "link");
        assert_eq!(content["entities"][1]["value"]["mutability"], "immutable");
    }

    #[test]
    fn markdown_render_prefers_links_and_preserves_atomic_content() {
        let article = json!({
            "title": "Example",
            "content_state": {
                "blocks": [
                    {"text":"🙂 a[b]", "entityRanges":[{"key":0,"offset":3,"length":4}],
                     "inlineStyleRanges":[{"style":"BOLD","offset":3,"length":4},
                                          {"style":"CODE","offset":1,"length":4}]},
                    {"type":"atomic","entityRanges":[{"key":1},{"key":2},{"key":3}]},
                    {"type":"ordered-list-item", "text":"First"},
                    {"type":"ordered-list-item", "text":"Second"},
                ],
                "entityMap": [
                    {"key":"0","value":{"type":"LINK","data":{"url":"https://example.com/a)"}}},
                    {"key":"1","value":{"type":"DIVIDER","data":{}}},
                    {"key":"2","value":{"type":"TWEET","data":{"tweetId":"45"}}},
                    {"key":"3","value":{"type":"MEDIA","data":{"caption":"Diagram","mediaItems":[{"mediaId":"11"}]}}}
                ],
            },
            "media_entities": [{"media_id":"11","media_info":{"original_img_url":"https://pbs.twimg.com/test.jpg"}}],
        });
        let (title, markdown) = parse(&article, &HashMap::new());
        assert_eq!(title, Some("Example"));
        assert_eq!(
            markdown.as_deref(),
            Some(
                "🙂 [a\\[b\\]](https://example.com/a%29)\n\n---\n\n> [Embedded Tweet](https://x.com/i/status/45)\n\n![Diagram](https://pbs.twimg.com/test.jpg)\n\n1. First\n\n2. Second"
            )
        );
    }
}
