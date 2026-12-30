//! Persistent account ID expressions shared by query filters and their indexes.
//! Preserve the original markers in settled snapshots and legacy parent links.
use std::sync::LazyLock;

pub(crate) fn has_injected_id(id: &str) -> bool {
    id.chars().any(|c| !c.is_whitespace() && c != '\u{feff}')
}

// Test for Unicode whitespace (including a BOM) without trimming a meaningful
// historical ID. SQLite and PostgreSQL both accept an explicit ltrim character set.
pub(crate) const INJECTED_ID: &str = concat!(
    "CASE WHEN json_valid(pricing_snapshot) THEN
     CASE WHEN json_type(pricing_snapshot,'$.injected_account_id')='text'
          AND ltrim(json_extract(pricing_snapshot,'$.injected_account_id'),'",
    " \t\n\r\u{b}\u{c}\u{85}\u{a0}\u{1680}\u{2000}\u{2001}\u{2002}\u{2003}\u{2004}",
    "\u{2005}\u{2006}\u{2007}\u{2008}\u{2009}\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}\u{feff}",
    "')<>''
          THEN json_extract(pricing_snapshot,'$.injected_account_id') END END"
);

pub(crate) static UNASSIGNED: LazyLock<String> =
    LazyLock::new(|| format!("upstream_account_id IS NULL AND ({INJECTED_ID}) IS NULL"));

// An arbitrary historical ID may exceed PostgreSQL's B-tree entry limit.
// The prefix covers every signed i64 used by admission. Reports also check
// the original marker when the requested value can reach the prefix length.
pub(crate) const INJECTED_PREFIX: usize = 64;
pub(crate) fn injected_index_key(postgres: bool) -> &'static str {
    static PG_KEY: LazyLock<String> =
        LazyLock::new(|| format!("left(({INJECTED_ID}),{INJECTED_PREFIX})"));
    if postgres { &PG_KEY } else { INJECTED_ID }
}

// Index only numeric parent links. Guard the legacy JSON before accessing
// it and compare decimal text on both backends, including IDs above 2^53.
pub(crate) const SHADOW_PARENT: &str =
    "CAST(json_extract(CASE WHEN json_valid(meta) THEN meta END,'$.parent_account_id') AS TEXT)";
pub(crate) const SHADOW_SCOPE: &str = "channel='gpt' AND json_type(CASE WHEN json_valid(meta) THEN meta END,'$.parent_account_id')='integer'";
