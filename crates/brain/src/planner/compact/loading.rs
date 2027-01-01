//! What says on a screen that something is still to come: "Loading…", "Please
//! wait while we look for a table", or a bar that does not know how far it is.

use deskmage_core::snapshot::{Element, Role};

/// Texts that say so, with or without dots after them.
const ALONE: &[&str] = &[
    "loading",
    "one moment",
    "one moment please",
    "just a moment",
    "just a second",
    "lädt",
    "wird geladen",
    "einen moment bitte",
    "chargement",
    "chargement en cours",
    "cargando",
    "un momento por favor",
    "caricamento",
    "caricamento in corso",
    "carregando",
    "a carregar",
    "bezig met laden",
    "ładowanie",
    "trwa ładowanie",
    "読み込み中",
    "読み込み中です",
    "加载中",
    "正在加载",
    "載入中",
    "로딩 중",
    "불러오는 중",
];

/// Beginnings of such texts, however they go on.
const WAIT: &[&str] = &[
    "please wait",
    "bitte warten",
    "veuillez patienter",
    "merci de patienter",
    "espere por favor",
    "por favor espere",
    "attendere prego",
    "aguarde por favor",
    "por favor aguarde",
    "even geduld",
    "proszę czekać",
];

/// Beginnings that say so only if the text ends in dots: "Searching 3 shops…".
/// "Searching" alone can be a chapter, and "Checking" an account. "Saving…" is
/// none: many editors say it after each word.
const DOES: &[&str] = &[
    "loading",
    "calculating",
    "checking",
    "connecting",
    "downloading",
    "fetching",
    "generating",
    "getting",
    "logging in",
    "preparing",
    "processing",
    "redirecting",
    "refreshing",
    "searching",
    "sending",
    "signing in",
    "submitting",
    "updating",
    "uploading",
    "verifying",
    "working",
    "lade",
    "suche",
    "chargement",
    "recherche",
    "cargando",
    "buscando",
    "caricamento",
    "carregando",
    "laden",
    "zoeken",
    "ładowanie",
    "wczytywanie",
];

/// The same for endings: "Ergebnisse werden geladen…".
const DONE: &[&str] = &[
    "wird geladen",
    "werden geladen",
    "wordt geladen",
    "worden geladen",
];

/// A text that is longer says more than that.
const LONGEST: usize = 80;

/// Whether that is a bar or a wheel that shows how far something is, or that it
/// goes on. Each system calls them something else.
pub(crate) fn is_a_bar(role: &Role) -> bool {
    ["progress_bar", "progressindicator", "busyindicator"].contains(&role.as_str())
}

/// The elements that say so.
pub(crate) fn signs(elements: &[Element]) -> impl Iterator<Item = &Element> {
    elements.iter().filter(|e| match &e.role {
        r if is_a_bar(r) => e.value.as_deref().is_none_or(|v| v.trim().is_empty()),
        Role::StaticText
        | Role::Heading
        | Role::Image
        | Role::Group
        | Role::Button
        | Role::Other(_) => says_so(&e.label),
        // Something to choose is called that.
        _ => false,
    })
}

fn says_so(text: &str) -> bool {
    let text = text.trim();
    if text.chars().count() > LONGEST {
        return false;
    }
    let text = text.to_lowercase();
    let dots = text.ends_with('…') || text.ends_with("...");
    let bare = text.trim_end_matches(['…', '.', '!', ' ']).replace(',', "");
    let begins = |with: &&str| {
        let rest = bare.strip_prefix(with);
        rest.is_some_and(|r| !r.starts_with(char::is_alphanumeric))
    };
    ALONE.contains(&bare.as_str())
        || WAIT.iter().any(begins)
        || dots && (DOES.iter().any(begins) || DONE.iter().any(|d| bare.ends_with(d)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_says_that_something_is_to_come() {
        for text in [
            "Loading",
            "Loading...",
            " Loading… ",
            "Loading your inbox…",
            "Please wait",
            "Please wait while we look for a table.",
            "Just a moment...",
            "One moment, please",
            "Searching 3 shops…",
            "Sending…",
            "Wird geladen",
            "Ergebnisse werden geladen…",
            "Einen Moment, bitte …",
            "Cargando…",
            "読み込み中…",
        ] {
            assert!(says_so(text), "{text}");
        }
        for text in [
            "",
            "…",
            "Loading dock",
            "Loadings…",
            "Checking",
            "Searching",
            "Saving…",
            "Laden",
            "Das Auto wird am Morgen geladen",
            "Show more…",
            "Download…",
            "We do not know how loading works...",
            "Please see the notes on loading a page before you go on with the next step…",
            "Loading a page takes longer than it did ten years ago, as most of them have become much \
             larger…",
        ] {
            assert!(!says_so(text), "{text}");
        }
    }
}
