use std::sync::LazyLock;

use fancy_regex::Regex;
use unicode_normalization::UnicodeNormalization;

const TRANSFORMED_URL_LENGTH: usize = 23;
const TLDS: &str = concat!(
    "com|org|net|edu|gov|mil|int|io|co|ai|app|dev|me|tv|gg|xyz|info|biz|tech|cloud|",
    "news|live|shop|store|site|online|blog|page|link|so|sh|to|ly|gl|be|de|uk|fr|jp|",
    "cn|kr|ca|au|in|br|es|it|nl|se|ch|ru|pl|tw|hk|sg|eu|us|nz|id|vn|th|mx|ar|cl|za|",
    "pro|club|top|icu|vip|cc|fm|im|is|la|vc|ws|ag|am|at|cz|dk|fi|gr|hu|ie|il|no|pt|",
    "ro|sk|tr|ua|ac|pub|run|bot|fun|wtf|lol|new|now|one|art|inc|nyc|ooo|tel|xxx",
);
static URL: LazyLock<Regex> = LazyLock::new(|| {
    let with_protocol = r#"(?<![\w@])https?://[^\s<>{}\[\]"']+"#;
    let bare = format!(
        r#"(?<![\w@/.#])(?:[a-z0-9](?:[a-z0-9-]{{0,61}}[a-z0-9])?\.)+(?:{TLDS}|xn--[a-z0-9-]{{2,59}})(?![\w@])(?::\d{{1,5}})?(?:[/?#][^\s<>{{}}\[\]"']*)?"#
    );
    Regex::new(&format!("(?i)(?:{with_protocol}|{bare})")).expect("URL detection regex")
});

fn url_without_punctuation(mut url: &str) -> &str {
    loop {
        let before = url;
        url = url.trim_end_matches(['.', ',', '!', '?', ':', ';', '\'', '"']);
        for (opening, closing) in [('(', ')'), ('[', ']'), ('{', '}')] {
            while url.ends_with(closing)
                && url.matches(closing).count() > url.matches(opening).count()
            {
                url = &url[..url.len() - closing.len_utf8()];
            }
        }
        if url == before {
            return url;
        }
    }
}

fn emoji_base(ch: char) -> bool {
    matches!(ch as u32,
        0x203C | 0x2049 | 0x2122 | 0x2139 | 0x3030 | 0x303D | 0x3297 | 0x3299
        | 0x2190..=0x21FF | 0x2300..=0x23FF | 0x25AA..=0x25FE | 0x2600..=0x27BF
        | 0x2934..=0x2935 | 0x2B05..=0x2B55 | 0x1F000..=0x1FAFF | 0x1FC00..=0x1FFFF)
}

fn skip_suffix(text: &[char], start: usize) -> usize {
    start
        + text[start..]
            .iter()
            .take_while(
                |&&ch| matches!(ch as u32, 0xFE0E | 0xFE0F | 0x1F3FB..=0x1F3FF | 0xE0020..=0xE007F),
            )
            .count()
}

fn emoji_end(text: &[char], start: usize) -> Option<usize> {
    let first = text[start];
    let next = text.get(start + 1).copied();

    if matches!(first, '#' | '*' | '0'..='9') {
        let end = start + 1 + usize::from(next == Some('\u{FE0F}'));
        return (text.get(end) == Some(&'\u{20E3}')).then_some(end + 1);
    }
    if matches!(first as u32, 0x1F1E6..=0x1F1FF) {
        return Some(
            start + 1 + usize::from(next.is_some_and(|ch| matches!(ch as u32, 0x1F1E6..=0x1F1FF))),
        );
    }
    if matches!(first, '©' | '®') {
        return (next == Some('\u{FE0F}')).then(|| skip_suffix(text, start + 2));
    }
    if !emoji_base(first) {
        return None;
    }
    let mut end = skip_suffix(text, start + 1);
    while text.get(end) == Some(&'\u{200D}') && text.get(end + 1).copied().is_some_and(emoji_base) {
        end = skip_suffix(text, end + 2);
    }
    Some(end)
}

fn weighted_segment(segment: &str) -> usize {
    let chars: Vec<char> = segment.chars().collect();
    let mut weight = 0;
    let mut offset = 0;
    while let Some(&ch) = chars.get(offset) {
        if let Some(end) = emoji_end(&chars, offset) {
            weight += 2;
            offset = end;
            continue;
        }
        weight += if matches!(ch as u32, 0..=0x10FF | 0x2000..=0x200D | 0x2010..=0x201F | 0x2032..=0x2037)
        {
            1
        } else {
            2
        };
        offset += 1;
    }
    weight
}

/// Measure a post using the legacy CLI's NFC, URL, and emoji weighting.
pub(crate) fn tweet_weighted_length(text: &str) -> usize {
    let normalized: String = text.nfc().collect();
    let mut weight = 0;
    let mut cursor = 0;
    for matched in URL.find_iter(&normalized).map_while(Result::ok) {
        let url = url_without_punctuation(matched.as_str());
        if !url.is_empty() {
            weight +=
                weighted_segment(&normalized[cursor..matched.start()]) + TRANSFORMED_URL_LENGTH;
            cursor = matched.start() + url.len();
        }
    }
    weight + weighted_segment(&normalized[cursor..])
}

#[cfg(test)]
mod tests {
    use super::tweet_weighted_length;

    #[test]
    fn weighted_length_preserves_source_unicode_and_url_rules() {
        let examples = [
            ("A\u{0301}B", 2),
            ("Hi http://test.co", 26),
            ("See example.com/a/very/long/path", 27),
            ("See config.yaml and README.md", 29),
            ("你好", 4),
            ("🇺🇸", 2),
            ("👨‍👩‍👧‍👦", 2),
            ("® ©️", 4),
            ("(https://example.com/a(b)).", 26),
        ];
        for (text, length) in examples {
            assert_eq!(tweet_weighted_length(text), length, "{text:?}");
        }
        assert_eq!(tweet_weighted_length(&"é".repeat(280)), 280);
        assert_eq!(tweet_weighted_length(&"你".repeat(141)), 282);
    }
}
