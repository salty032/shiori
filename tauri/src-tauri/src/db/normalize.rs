use unicode_general_category::{get_general_category, GeneralCategory};
use unicode_normalization::UnicodeNormalization;

/// Must stay in sync with `app/src/shared/normalize.ts` (`SEARCH_NORMALIZE_VERSION`).
pub const SEARCH_NORMALIZE_VERSION: u32 = 1;

pub const MAX_SEARCH_TERMS: usize = 8;

/// Normalizes text for search matching with 100% parity to `app/src/shared/normalize.ts`:
/// 1. NFKC normalization
/// 2. Lowercase
/// 3. Full-width Katakana (`ァ`..=`ヶ`, U+30A1..=U+30F6) -> Hiragana (minus 0x60); preserves `ー` (U+30FC)
/// 4. Strips Unicode categories P (punctuation), S (symbol), Z (separator), Cf (format),
///    whitespace, and variation selectors U+FE0E / U+FE0F.
pub fn normalize_search_text(input: &str) -> String {
    let nfkc: String = input.nfkc().collect();
    let lower = nfkc.to_lowercase();
    let mut out = String::with_capacity(lower.len());

    for ch in lower.chars() {
        let mapped = if ('\u{30A1}'..='\u{30F6}').contains(&ch) {
            char::from_u32(ch as u32 - 0x60).unwrap_or(ch)
        } else {
            ch
        };
        if is_stripped_char(mapped) {
            continue;
        }
        out.push(mapped);
    }
    out
}

fn is_stripped_char(ch: char) -> bool {
    if ch.is_whitespace() || ch == '\u{FE0E}' || ch == '\u{FE0F}' {
        return true;
    }
    matches!(
        get_general_category(ch),
        GeneralCategory::ConnectorPunctuation
            | GeneralCategory::DashPunctuation
            | GeneralCategory::OpenPunctuation
            | GeneralCategory::ClosePunctuation
            | GeneralCategory::InitialPunctuation
            | GeneralCategory::FinalPunctuation
            | GeneralCategory::OtherPunctuation
            | GeneralCategory::MathSymbol
            | GeneralCategory::CurrencySymbol
            | GeneralCategory::ModifierSymbol
            | GeneralCategory::OtherSymbol
            | GeneralCategory::SpaceSeparator
            | GeneralCategory::LineSeparator
            | GeneralCategory::ParagraphSeparator
            | GeneralCategory::Format
    )
}

pub fn build_search_text(title: Option<&str>, memo: Option<&str>) -> String {
    format!(
        "{}\n{}",
        normalize_search_text(title.unwrap_or("")),
        normalize_search_text(memo.unwrap_or(""))
    )
}

pub fn build_search_text_with_ocr(
    title: Option<&str>,
    memo: Option<&str>,
    ocr: Option<&str>,
) -> String {
    let base = build_search_text(title, memo);
    let norm_ocr = normalize_search_text(ocr.unwrap_or(""));
    if norm_ocr.is_empty() {
        base
    } else {
        format!("{base}\n{norm_ocr}")
    }
}

/// Splits raw query on whitespace before normalization so multi-word queries match in any order.
pub fn search_terms(raw: &str) -> Vec<String> {
    raw.split_whitespace()
        .map(normalize_search_text)
        .filter(|s| !s.is_empty())
        .take(MAX_SEARCH_TERMS)
        .collect()
}

/// Extracts hostname from a URL (stripping leading `www.`) using WHATWG URL parsing.
/// Matches `app/src/shared/url-host.ts`.
pub fn url_host(raw: &str) -> Option<String> {
    let parsed = url::Url::parse(raw.trim()).ok()?;
    let host = parsed.host_str()?;
    let lower = host.to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }
    Some(lower.strip_prefix("www.").unwrap_or(&lower).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_japanese_and_fullwidth_identically_to_js() {
        // Canonical snapshot vectors from app/src/shared/normalize.test.ts (SEARCH_NORMALIZE_VERSION == 1)
        assert_eq!(SEARCH_NORMALIZE_VERSION, 1);
        assert_eq!(normalize_search_text("ﾄﾞｷﾄﾞｷ"), "どきどき");
        assert_eq!(normalize_search_text("ＤＡＹＢＹＥ"), "daybye");
        assert_eq!(normalize_search_text("【推しの子】第1話"), "推しの子第1話");
        assert_eq!(normalize_search_text("春野 - DAYBYE (Music Video)"), "春野daybyemusicvideo");
        assert_eq!(normalize_search_text("サーバー"), "さーばー");
        assert_eq!(normalize_search_text("サーバ"), "さーば");
        assert_eq!(normalize_search_text("🏴\u{200d}☠️"), "");
        assert_eq!(normalize_search_text("ｱﾆﾒ １２話！"), "あにめ12話");
        assert_eq!(normalize_search_text("Re:ゼロ　第1話"), "reぜろ第1話");
        assert_eq!(normalize_search_text("★★★"), "");
        // Idempotent
        let sample = "【MV】春野 - DAYBYE ﾄﾞｷﾄﾞｷ １２話";
        assert_eq!(normalize_search_text(&normalize_search_text(sample)), normalize_search_text(sample));
    }

    #[test]
    fn splits_terms_before_normalization() {
        assert_eq!(search_terms("指揮官 春野"), vec!["指揮官", "春野"]);
        assert_eq!(search_terms("   !!!  "), Vec::<String>::new());
    }

    #[test]
    fn extracts_host_without_www() {
        assert_eq!(
            url_host("https://www.nicovideo.jp/watch/sm123"),
            Some("nicovideo.jp".to_string())
        );
        assert_eq!(
            url_host("https://abema.tv/video/episode/1"),
            Some("abema.tv".to_string())
        );
        assert_eq!(url_host("bad scheme://example.com"), None);
        assert_eq!(url_host("not a url"), None);
    }
}
