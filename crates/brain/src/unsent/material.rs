//! What of a request is said to us, and what is only in it: a quote, a letter
//! that was pasted, what goes in a form or on a list. "Please register" in
//! there is no order. A plain "and send it" at the end of it is one.

use super::{Gap, LAST_ORDER, Word, is, languages, tells};

/// How a letter begins, in all of the languages. A `_` is a space.
const LETTER: &str = "dear hi hello hey to_whom good_morning good_afternoon good_evening \
     querido querida queridos queridas estimad* hola buenos_dias buenas_tardes \
     cher chere chers cheres bonjour bonsoir salut madame monsieur \
     liebe lieber liebes sehr_geehrte* hallo guten_tag guten_morgen guten_abend \
     prezad* caro cara caros caras ola bom_dia boa_tarde cari care gentile gentili buongiorno \
     buonasera ciao beste geachte goedemorgen goedemiddag hej kara basta_* szanown* drogi droga \
     drodzy czesc dzien_dobry sayin sevgili merhaba iyi_gunler halo yth kepada selamat_* \
     уважаем* здравствуй* привет дорогой дорогая дорогие добрый_* шановн* привіт дорога доброго_* \
     拝啓 您好 你好 尊敬的 亲爱的 親愛的 안녕하세요 प्रिय नमस्ते namaste عزيز* مرحبا سلام*";

/// "Answer this mail. …"
const READS: &str = "mail mails email emails letter letters message messages text texts invitation invite flyer \
     flier leaflet poster ad advert advertisement note notes article post info information data details \
     review comment quote paragraph announcement newsletter paste snippet";

/// What tells its readers to sign up.
const CALLS: &str = "flyer flier leaflet poster ad advert advertisement announcement newsletter invitation \
     invite brochure";

/// What a field is called that takes a text, in all of the languages, and not
/// only a name or a number. The text goes on behind its first sentence.
const TEXTS: &str = "message messages msg text texts comment comments note notes remark remarks letter \
     caption subject body description feedback question answer reply mail email post tweet reason \
     mensaje texto comentario comentarios nota notas \
     texte commentaire remarque \
     nachricht kommentar bemerkung anmerkung notiz \
     mensagem observacoes messaggio testo commento \
     bericht tekst opmerking notitie meddelande anteckning \
     wiadomosc komentarz uwagi mesaj* metin yorum pesan teks komentar catatan \
     сообщени текст комментари примечани заметк повідомленн коментар приміт нотат \
     メモ メッセージ コメント 本文 備考 内容 留言 备注 備註 消息 訊息 笔记 筆記 \
     메모 메시지 댓글 비고 내용 संदेश मैसेज टिप्पणी नोट رسال تعليق ملاحظ نص";

/// Before a colon, these say that there is something to do.
const OPENS: &str = "to do todo task tasks job jobs request important urgent please now also next then \
     first second third finally last one two three 1* 2* 3* 4* 5* 6* 7* 8* 9* step more another \
     thing things quick small big ps this the following here here's heres what i we need you want \
     would like and so ok okay \
     tarea importante tache s'il aufgabe bitte wichtig tarefa compito taak uppgift \
     zadanie gorev tugas задача завдання 任务 任務 タスク 할일 काम مهمة";

/// "Register me with this:" does not name a field.
const TELLS: &str = "me us it them this that these those following below here now";

/// What one goes on with behind the last value, in all of the languages.
const THEN: &str = "then luego despues entonces puis ensuite apres dann danach anschliessend depois poi \
     dopo daarna vervolgens dan sedan darefter potem nastepnie sonra ardindan lalu kemudian setelah \
     потом затем потім далі 然后 然後 最后 最後 そして それから 그리고 फिर phir ثم";

/// What comes next in the sentence is what to write: "a note that says".
const SAYS: &str =
    "say says saying reads content contents titled title line lines type typing wording";

/// "Add clean the oven, book a car and order the trim to my tasks", in all of
/// the languages.
const ADDS: &str = "add put include append insert write type jot note anade anadir agrega agregar pon apunta \
     ajoute ajoutez mets setz setze schreib schreibe fuge adiciona adicione coloca coloque aggiungi \
     metti segna voeg zet lagg dodaj dopisz wpisz ekle ekler yaz tambahkan catat добавь добавьте запиши \
     додай додайте 追加 入れて 添加 加入 加到 추가 적어 जोड़ jod* اضف";
const LISTS: &str = "list lists task tasks todo todos reminder reminders note notes agenda \
     lista listas tarea tareas recordatorios notas liste taches rappels aufgaben aufgabenliste \
     einkaufsliste merkliste notizen tarefas lembretes elenco promemoria attivita lijst lijstje \
     taken herinneringen listan uppgifter paminnelser liscie listy zadan zadania listeme listesine \
     listemize gorevlerime notlarima daftar tugas pengingat catatan \
     список списка списку задач* напоминани* завдан* нагадуван* \
     リスト タスク メモ 列表 清单 清單 待办 待辦 목록 리스트 할일 메모 सूची लिस्ट قائم*";

/// "Thanks!" may come behind an order.
const THANKS: &str = "thanks thank you thx please cheers ty so much many a lot very";

/// In a letter, somebody asks for this: "please complete the form and send it".
const RETURNS: &str =
    "fill filled complete completed return returned sign signed print printed attach";

fn is_one_of(word: &Word, all: &str) -> bool {
    let text = languages::fold(&word.text);
    let is_part = |of: &str| !of.is_ascii() && word.text.contains(of.trim_end_matches('*'));
    all.split_whitespace()
        .any(|of| is(&text, of) || is_part(of))
}

/// The sentences of `request`, each with all that comes behind it.
fn sentences(request: &str) -> impl Iterator<Item = (&str, &str)> {
    let ends = |c: char| matches!(c, '.' | '!' | '?' | '\n' | '。' | '！' | '？' | '।');
    let mut from = 0;
    request.match_indices(ends).map(move |(at, end)| {
        let to = at + end.len();
        let sentence = &request[from..to];
        from = to;
        (sentence, &request[to..])
    })
}

/// A letter that was pasted into `request`, up to the end.
pub(crate) fn letter(request: &str) -> &str {
    let has_words = |(sentence, _): &(&str, &str)| sentence.contains(char::is_alphanumeric);
    let mut sentences = sentences(request).skip_while(|s| !has_words(s));
    let letter = sentences.find(|(_, rest)| begins_a_letter(rest));
    letter.map_or("", |(_, letter)| letter)
}

/// What was pasted into `request`, up to its end: a letter, what "this mail"
/// says, and all below the first line, if that is no list of what to do.
pub(super) fn pasted(request: &str) -> &str {
    let mut count = 0;
    let mut is_a_list = false;
    let mut sentences = sentences(request);
    let text = sentences.find(|(sentence, _)| {
        let words = super::words(sentence);
        let has = |all: &str| words.iter().any(|w| is_one_of(w, all));
        is_a_list |= has("do todo task tasks job jobs step steps");
        // What comes below "Hi!" or "What I need:" is still said to us.
        if !words.iter().all(|w| is_one_of(w, OPENS)) {
            count += words.len();
        }
        count > 2 && !is_a_list && (sentence.ends_with('\n') || is_about_a_text(&words))
    });
    let text = text.map_or("", |(_, text)| text);
    let letter = letter(request);
    if letter.len() > text.len() {
        letter
    } else {
        text
    }
}

/// "Answer this mail", "translate this into German", "from the flyer"
fn is_about_a_text(words: &[Word]) -> bool {
    let reads = |w: &Word| is_one_of(w, READS);
    let next = |i: usize| words.get(i + 1).filter(|w| w.gap == Gap::None);
    (0..words.len()).any(|i| match &*words[i].text {
        "this" | "these" | "following" => match next(i) {
            Some(w) if w.text == "in" => next(i + 1).is_some(),
            Some(w) => reads(w) || is_one_of(w, "on into to for with from"),
            None => true,
        },
        "from" | "with" | "using" => {
            let mut near = words[i + 1..].iter().take(3);
            near.any(|w| is_one_of(w, CALLS))
        }
        "below" => words.iter().any(reads),
        _ => false,
    })
}

fn begins_a_letter(text: &str) -> bool {
    let begin: String = text.chars().take(40).collect();
    let words =
        begin.split(|c: char| c.is_whitespace() || matches!(c, ',' | '!' | '"' | '“' | '„'));
    let words = words.filter(|w| !w.is_empty()).take(2);
    let words: Vec<String> = words.map(|w| languages::fold(&w.to_lowercase())).collect();
    let Some(first) = words.first() else {
        return false;
    };
    let both = words.join("_");
    LETTER.split_whitespace().any(|of| match of.contains('_') {
        true => is(&both, of),
        false if of.is_ascii() => is(first, of),
        // Some languages have no spaces.
        false => first.starts_with(&languages::fold(of.trim_end_matches('*'))),
    })
}

/// `request` without what it quotes, if that is a sentence: a letter that says
/// "please send this back" does not say so to us.
pub(super) fn unquoted(request: &str) -> String {
    let mut parts = request.split(['"', '“', '”', '„', '«', '»']);
    let mut rest = parts.next().unwrap_or_default().to_string();
    while let Some(quoted) = parts.next() {
        let after = parts.next();
        let is_long = quoted.split_whitespace().count() > 3 && !quoted.contains('\n');
        match after {
            Some(_) if is_long => rest.push_str(" (…) "),
            _ => rest.push_str(quoted),
        }
        rest.push_str(after.unwrap_or_default());
    }
    if rest.chars().any(char::is_alphanumeric) {
        rest
    } else {
        request.into()
    }
}

/// How far something goes on that is to be written.
#[derive(Clone, Copy, PartialEq)]
enum Until {
    Sentence,
    End,
}

/// What one is asked to do in `words`, and what is to be written somewhere, or
/// to be read: "Message: please send it back", "Answer this invitation: …".
pub(super) fn apart(words: Vec<Word>) -> (Vec<Word>, Vec<Word>) {
    let mut is_written = Vec::with_capacity(words.len());
    let mut until = None;
    while is_written.len() < words.len() {
        let from = is_written.len();
        let next = (from + 1..words.len()).find(|i| words[*i].gap > Gap::None);
        let clause = &words[from..next.unwrap_or(words.len())];
        let has = |all: &str| clause.iter().any(|w| is_one_of(w, all));
        let begins = clause[0].gap == Gap::Sentence;
        if until == Some(Until::Sentence) && (begins || is_one_of(&clause[0], THEN)) {
            until = None;
        }
        let has_colon = clause.last().is_some_and(|w| w.names);
        let opens = clause.iter().all(|w| is_one_of(w, OPENS));
        let long: usize = clause.iter().map(|w| w.text.chars().count()).sum();
        let is_name = match clause.len() {
            1 => long <= 20,
            2 | 3 => from > 0 && !has(TELLS),
            _ => false,
        };
        let is_name = has_colon && is_name && !opens;
        is_written.resize(from + clause.len(), until.is_some() || is_name);
        if has_colon && (!is_name && !opens || has(TEXTS)) {
            until = Some(Until::End);
        } else if is_name && from > 0 || has(SAYS) || begins && fills_a_list(&words[from..]) {
            until = until.or(Some(Until::Sentence));
        }
    }
    let all = words.into_iter().zip(is_written);
    let (written, asked): (Vec<_>, Vec<_>) = all.partition(|(_, is_written)| *is_written);
    let words = |all: Vec<(Word, bool)>| all.into_iter().map(|(w, _)| w).collect();
    (words(asked), words(written))
}

/// Does the sentence at the beginning of `words` put several things on a list?
/// Not so if its first part does: "Put milk on my list and book a table".
fn fills_a_list(words: &[Word]) -> bool {
    let up_to = |gap: Gap| {
        let next = words.iter().skip(1).position(|w| w.gap >= gap);
        &words[..next.map_or(words.len(), |at| at + 1)]
    };
    let does = |words: &[Word]| {
        let has = |all| words.iter().any(|w| is_one_of(w, all));
        has(ADDS) && has(LISTS)
    };
    does(up_to(Gap::Sentence)) && !does(up_to(Gap::Part))
}

/// Does what is `written` end with an order to send it?
pub(super) fn is_sent(written: &[Word]) -> bool {
    let mut end = written.len();
    let last = loop {
        let from = written[..end]
            .iter()
            .rposition(|w| w.gap == Gap::Sentence)
            .unwrap_or(0);
        let last = &written[from..end];
        if from == 0 || !last.iter().all(|w| is_one_of(w, THANKS)) {
            break last;
        }
        end = from;
    };
    let is_in_a_letter = last.iter().any(|w| is_one_of(w, RETURNS));
    !is_in_a_letter && (tells(last, &LAST_ORDER, "and then now") || languages::ends(last))
}
