//! PDF text search with Unicode-aware matching and word-coordinate results.
use crate::document::Document;
use anyhow::Result;
use regex::{Regex, RegexBuilder};
#[derive(Clone, Copy, Default)]
pub struct Options {
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub regex: bool,
}
pub type Hit = (usize, usize, usize);
pub fn pattern(query: &str, options: Options) -> Result<Option<Regex>> {
    if query.trim().is_empty() {
        return Ok(None);
    }
    let text = if options.regex {
        query.to_owned()
    } else {
        query
            .split_whitespace()
            .map(regex::escape)
            .collect::<Vec<_>>()
            .join(r"\s+")
    };
    let text = if options.whole_word {
        format!(r"\b(?:{text})\b")
    } else {
        text
    };
    Ok(Some(
        RegexBuilder::new(&text)
            .case_insensitive(!options.case_sensitive)
            .size_limit(8 * 1024 * 1024)
            .build()?,
    ))
}
pub fn find(document: &Document, query: &str, options: Options) -> Result<Vec<Hit>> {
    find_until(
        document,
        query,
        options,
        &std::sync::atomic::AtomicBool::new(false),
    )
}
pub fn find_until(
    document: &Document,
    query: &str,
    options: Options,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<Vec<Hit>> {
    if query.trim().is_empty() {
        return Ok(vec![]);
    }
    if options.regex {
        let Some(pattern) = pattern(query, options)? else {
            return Ok(vec![]);
        };
        document.ensure_all_text_until(cancel)?;
        return Ok(document
            .pages
            .iter()
            .enumerate()
            .take_while(|_| !cancel.load(std::sync::atomic::Ordering::Relaxed))
            .flat_map(|(page, content)| {
                content
                    .find_regex(&pattern)
                    .into_iter()
                    .map(move |(start, end)| (page, start, end))
            })
            .collect());
    }

    let normalized = query.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.is_empty() {
        return Ok(vec![]);
    }
    let normalized_lower = if options.case_sensitive {
        String::new()
    } else {
        normalized.to_ascii_lowercase()
    };
    document.ensure_all_text_until(cancel)?;
    let mut fallback: Option<Regex> = None;
    let mut hits = Vec::new();
    for (page, content) in document.pages.iter().enumerate() {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            break;
        }
        let page_hits = if let Some(literal_hits) = content.find_literal(
            &normalized,
            &normalized_lower,
            options.case_sensitive,
            options.whole_word,
        ) {
            literal_hits
        } else {
            let compiled = match &fallback {
                Some(re) => re,
                None => {
                    let Some(re) = pattern(query, options)? else {
                        return Ok(vec![]);
                    };
                    fallback.insert(re)
                }
            };
            content.find_regex(compiled)
        };
        hits.extend(page_hits.into_iter().map(|(start, end)| (page, start, end)));
    }
    Ok(hits)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn literal_phrase_case_unicode_and_regex_options() {
        let defaults = Options::default();
        assert!(
            pattern("résumé", defaults)
                .unwrap()
                .unwrap()
                .is_match("RÉSUMÉ")
        );
        assert!(pattern("a.b", defaults).unwrap().unwrap().is_match("a.b"));
        assert!(!pattern("a.b", defaults).unwrap().unwrap().is_match("axb"));
        assert!(
            pattern("hello  research", defaults)
                .unwrap()
                .unwrap()
                .is_match("hello research")
        );
        let whole = Options {
            whole_word: true,
            ..defaults
        };
        assert!(
            !pattern("cat", whole)
                .unwrap()
                .unwrap()
                .is_match("concatenate")
        );
        assert!(pattern("cat", whole).unwrap().unwrap().is_match("a cat."));
        assert!(
            !pattern(
                "Word",
                Options {
                    case_sensitive: true,
                    ..defaults
                }
            )
            .unwrap()
            .unwrap()
            .is_match("word")
        );
        assert!(
            pattern(
                "[",
                Options {
                    regex: true,
                    ..defaults
                }
            )
            .is_err()
        );
        assert!(pattern(" ", defaults).unwrap().is_none());
    }

    #[test]
    fn literal_fast_path_matches_regex_on_ascii_unicode_and_boundaries() {
        let pages = crate::document::parse_bbox(
            r#"<doc>
                <page width="612" height="792">
                    <word xMin="0" yMin="0" xMax="10" yMax="10">The</word>
                    <word xMin="12" yMin="0" xMax="22" yMax="10">cat</word>
                    <word xMin="24" yMin="0" xMax="54" yMax="10">concatenate</word>
                    <word xMin="56" yMin="0" xMax="70" yMax="10">cat.</word>
                    <word xMin="72" yMin="0" xMax="90" yMax="10">(foo)</word>
                    <word xMin="92" yMin="0" xMax="110" yMax="10">reading</word>
                    <word xMin="112" yMin="0" xMax="124" yMax="10">lab</word>
                </page>
                <page width="612" height="792">
                    <word xMin="0" yMin="0" xMax="20" yMax="10">Über</word>
                    <word xMin="22" yMin="0" xMax="50" yMax="10">Résumé</word>
                    <word xMin="52" yMin="0" xMax="70" yMax="10">cat</word>
                </page>
            </doc>"#,
        )
        .unwrap();
        let queries = [
            "cat",
            "the",
            "The",
            "reading  lab",
            "(foo)",
            "über",
            "résumé",
            "zzz",
        ];
        for case_sensitive in [false, true] {
            for whole_word in [false, true] {
                let opts = Options {
                    case_sensitive,
                    whole_word,
                    regex: false,
                };
                for query in queries {
                    let re = pattern(query, opts).unwrap().unwrap();
                    let normalized = query.split_whitespace().collect::<Vec<_>>().join(" ");
                    let normalized_lower = normalized.to_ascii_lowercase();
                    for page in &pages {
                        let expected = page.find_regex(&re);
                        let actual = page
                            .find_literal(
                                &normalized,
                                &normalized_lower,
                                case_sensitive,
                                whole_word,
                            )
                            .unwrap_or_else(|| page.find_regex(&re));
                        assert_eq!(
                            actual, expected,
                            "mismatch for query={query:?} case_sensitive={case_sensitive} whole_word={whole_word}"
                        );
                    }
                }
            }
        }
    }
}
