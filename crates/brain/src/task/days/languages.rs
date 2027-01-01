//! Days as other languages name them: "12 de noviembre", "am 2. Februar",
//! "vendredi prochain", "jutro".
//!
//! What is also called like somebody, as "Mei" and "Maja" are, counts only
//! after a word such as "op" and "na", or where nothing but a day is asked for.

/// The months, from January on. Those that English has as well are not here.
const MONTHS: [&[&str]; 12] = [
    &[
        "januar", "jänner", "janvier", "janv", "enero", "ene", "gennaio", "janeiro", "januari",
        "stycznia",
    ],
    &[
        "februar",
        "februari",
        "février",
        "fevrier",
        "févr",
        "febrero",
        "febbraio",
        "fevereiro",
        "fev",
        "lutego",
    ],
    &[
        "märz", "maerz", "mär", "mrz", "mars", "marzo", "março", "maart", "mrt", "marts",
    ],
    &["avril", "avr", "abril", "abr", "aprile", "kwietnia"],
    &["mayo", "maggio", "maio"],
    &["juni", "juin", "junio", "giugno", "junho", "czerwca"],
    &[
        "juli", "juillet", "juil", "julio", "luglio", "julho", "lipca",
    ],
    &["août", "aout", "agosto", "augustus", "augusti", "sierpnia"],
    &[
        "septembre",
        "septiembre",
        "setiembre",
        "settembre",
        "setembro",
        "września",
        "wrzesnia",
    ],
    &[
        "oktober",
        "okt",
        "octobre",
        "octubre",
        "ottobre",
        "outubro",
        "października",
    ],
    &["novembre", "noviembre", "novembro", "listopada"],
    &[
        "dezember",
        "dez",
        "décembre",
        "decembre",
        "déc",
        "diciembre",
        "dicembre",
        "dezembro",
        "desember",
        "grudnia",
    ],
];
/// Those that somebody can be called.
const LIKE_NAMES: [(&str, usize); 6] = [
    ("marco", 2),
    ("marca", 2),
    ("mai", 4),
    ("mei", 4),
    ("maj", 4),
    ("maja", 4),
];
const WEEKDAYS: [&[&str]; 7] = [
    &[
        "montag",
        "lundi",
        "lunes",
        "lunedì",
        "lunedi",
        "segunda-feira",
        "maandag",
        "poniedziałek",
        "måndag",
        "mandag",
    ],
    &[
        "dienstag",
        "mardi",
        "martes",
        "martedì",
        "martedi",
        "terça-feira",
        "dinsdag",
        "wtorek",
        "tisdag",
        "tirsdag",
    ],
    &[
        "mittwoch",
        "mercredi",
        "miércoles",
        "miercoles",
        "mercoledì",
        "mercoledi",
        "quarta-feira",
        "woensdag",
        "środa",
        "środę",
        "onsdag",
    ],
    &[
        "donnerstag",
        "jeudi",
        "jueves",
        "giovedì",
        "giovedi",
        "quinta-feira",
        "donderdag",
        "czwartek",
        "torsdag",
    ],
    &[
        "freitag",
        "vendredi",
        "viernes",
        "venerdì",
        "venerdi",
        "sexta-feira",
        "vrijdag",
        "piątek",
        "fredag",
    ],
    &[
        "samstag",
        "sonnabend",
        "samedi",
        "sábado",
        "sabado",
        "sabato",
        "zaterdag",
        "sobota",
        "sobotę",
        "lördag",
        "lørdag",
    ],
    &[
        "sonntag",
        "dimanche",
        "domingo",
        "domenica",
        "zondag",
        "niedziela",
        "niedzielę",
        "söndag",
        "søndag",
    ],
];
/// Days that are near, and how many days it is to them. The longer ones first.
const NEAR: &[(&str, i32)] = &[
    ("depois de amanhã", 2),
    ("pasado mañana", 2),
    ("après demain", 2),
    ("après-demain", 2),
    ("i övermorgon", 2),
    ("i overmorgen", 2),
    ("i morgon", 1),
    ("i morgen", 1),
    ("übermorgen", 2),
    ("overmorgen", 2),
    ("dopodomani", 2),
    ("pojutrze", 2),
    ("morgen", 1),
    ("mañana", 1),
    ("demain", 1),
    ("domani", 1),
    ("amanhã", 1),
    ("jutro", 1),
    ("imorgon", 1),
    ("today", 0),
    ("tonight", 0),
    ("heute", 0),
    ("hoy", 0),
    ("aujourd'hui", 0),
    ("aujourd’hui", 0),
    ("oggi", 0),
    ("hoje", 0),
    ("vandaag", 0),
    ("dziś", 0),
    ("dzisiaj", 0),
    ("idag", 0),
    ("yesterday", -1),
    ("gestern", -1),
    ("ayer", -1),
    ("hier", -1),
    ("ieri", -1),
    ("ontem", -1),
    ("gisteren", -1),
    ("wczoraj", -1),
    ("igår", -1),
];
/// Before "morgen" and "mañana", these make it the morning.
const OF_THE_MORNING: &[&str] = &[
    "am", "guten", "jeden", "heute", "diesen", "den", "gestern", "goede", "la", "esta", "cada",
    "misma",
];
/// What can stand before a day, where no name does.
const BEFORE: &[&str] = &[
    "am",
    "den",
    "bis",
    "ab",
    "zum",
    "vom",
    "für",
    "nächsten",
    "nächster",
    "kommenden",
    "diesen",
    "el",
    "este",
    "próximo",
    "proximo",
    "para",
    "del",
    "al",
    "hasta",
    "le",
    "ce",
    "du",
    "au",
    "pour",
    "jusqu'au",
    "il",
    "questo",
    "prossimo",
    "per",
    "dal",
    "no",
    "na",
    "dia",
    "nesta",
    "neste",
    "próxima",
    "até",
    "op",
    "voor",
    "aanstaande",
    "volgende",
    "tot",
    "vanaf",
    "w",
    "we",
    "dnia",
    "do",
    "od",
    "på",
    "den",
    "till",
    "til",
    "nästa",
    "næste",
];
/// Before a weekday, these make it another one than the coming.
const OTHERS: &[&str] = &[
    "letzten",
    "letzter",
    "vergangenen",
    "jeden",
    "jeder",
    "dernier",
    "chaque",
    "tous",
    "pasado",
    "último",
    "cada",
    "scorso",
    "ogni",
    "passado",
    "passada",
    "todo",
    "toda",
    "vorige",
    "afgelopen",
    "elke",
    "ostatni",
    "każdy",
    "förra",
    "varje",
];
/// After a weekday, these say that it is the coming one.
const COMING: &[&str] = &["próximo", "proximo", "prochain", "prossimo", "próxima"];
/// Or the one that was.
const GONE: &[&str] = &[
    "pasado", "dernier", "scorso", "passado", "passada", "último",
];
/// Words that tell of something that has been.
pub(super) const PAST: &[&str] = &[
    "war", "waren", "hatte", "hatten", "était", "étaient", "avait", "fue", "fueron", "era",
    "había", "erano", "stato", "stata", "foi", "estava", "był", "była", "było", "byłem",
];

/// Words of something that has been, if they stand close to a day.
pub(super) const HAS_BEEN: &[&str] = &[
    "gekauft",
    "passiert",
    "verloren",
    "besucht",
    "bemerkt",
    "gekocht",
    "bezocht",
    "compré",
    "compró",
    "perdí",
    "perdió",
    "visité",
    "ocurrió",
    "acheté",
    "achetée",
    "perdu",
    "comprato",
    "perso",
    "visitato",
    "comprei",
    "perdi",
    "visitei",
    "aconteceu",
    "kupiłem",
    "kupiłam",
    "zgubiłem",
    "zgubiłam",
];

/// "Was", and "had", of one or of more.
pub(super) const WAS: &[&str] = &[
    "war",
    "waren",
    "hatte",
    "hatten",
    "était",
    "étais",
    "étions",
    "fui",
    "fue",
    "fuimos",
    "estuve",
    "estuvo",
    "estuvimos",
    "ero",
    "era",
    "eravamo",
    "stato",
    "stata",
    "estava",
    "estive",
    "foi",
    "byłem",
    "byłam",
    "był",
    "była",
    "było",
];

/// Whether `word` stands before a day, and not before a name.
pub(super) fn leads(word: &str) -> bool {
    BEFORE.contains(&word)
}

/// Which month that is. `is_a_day`: it is no name of somebody.
pub(super) fn month_of(word: &str, is_a_day: bool) -> Option<usize> {
    let safe = MONTHS.iter().position(|m| m.contains(&word));
    let named = || {
        let mut all = LIKE_NAMES.iter().filter(|_| is_a_day);
        all.find(|(m, _)| *m == word).map(|(_, n)| *n)
    };
    safe.or_else(named)
}

/// Of "1er", "1º" and "12e", the number.
pub(super) fn ordinal(word: &str) -> Option<u32> {
    let ends = ["er", "º", "ère", "ème", "ste", "de", "e"];
    let n = ends.iter().find_map(|e| word.strip_suffix(e))?;
    n.parse().ok().filter(|n| (1..=31).contains(n))
}

/// How many of the words `w` name a day near today, and how far it is.
/// `before`: the word before them.
pub(super) fn near(w: &[&str], before: &str) -> Option<(usize, i32)> {
    let begins = |said: &str| {
        let mut words = said.split(' ').enumerate();
        words.all(|(i, word)| w.get(i) == Some(&word))
    };
    let (said, days) = NEAR.iter().find(|(said, _)| begins(said))?;
    let is_morning = matches!(*said, "morgen" | "mañana") && OF_THE_MORNING.contains(&before);
    (!is_morning).then(|| (said.split(' ').count(), *days))
}

/// A weekday in another language.
pub(super) struct Weekday {
    pub words: usize,
    pub weekday: usize,
    /// It is the one that was.
    pub gone: bool,
}

/// The weekday that `w` begins with. `before`: the word before it.
pub(super) fn weekday(w: &[&str], before: &str) -> Option<Weekday> {
    let word = w.first()?;
    let weekday = WEEKDAYS.iter().position(|d| d.contains(word))?;
    let next = w.get(1).copied().unwrap_or_default();
    let comes = w.get(1..3) == Some(&["que", "viene"]) || w.get(1..3) == Some(&["que", "vem"]);
    let last = [
        "letzten",
        "letzter",
        "vorige",
        "afgelopen",
        "förra",
        "ostatni",
    ];
    let gone = GONE.contains(&next) || GONE.contains(&before) || last.contains(&before);
    Some(Weekday {
        words: match () {
            () if comes => 3,
            () if COMING.contains(&next) || GONE.contains(&next) => 2,
            () => 1,
        },
        weekday,
        gone,
    })
}

/// Whether `before` leaves the weekday after it the coming one.
pub(super) fn is_coming(before: &str) -> bool {
    !OTHERS.contains(&before)
}
