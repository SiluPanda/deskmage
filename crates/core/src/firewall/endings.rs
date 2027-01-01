//! Which button ends a form, where its name does not tell.
//!
//! The firewall knows many names of buttons that send something. Forms have more
//! of them: "Dispatch request", "Get my quote". What gives such a button away is
//! its place, right after the fields. So here are the names that say that one
//! does something else: it empties the form, goes a step back, opens a calendar.

use std::collections::HashSet;
use std::sync::LazyLock;

use super::normalize::label_key;
use super::{COMMITS_NOTHING_WORDS, any_phrase, names_a_search};

/// Words of buttons that take something back, or away.
const UNDOES: &str = "\
    clear reset erase cancel abort discard undo delete remove restart \
    löschen leeren zurücksetzen abbrechen verwerfen entfernen \
    borrar limpiar vaciar restablecer cancelar descartar eliminar quitar \
    effacer vider réinitialiser annuler supprimer retirer abandonner \
    cancella svuota reimposta annulla elimina rimuovi \
    limpar apagar redefinir excluir remover \
    wissen leegmaken annuleren verwijderen \
    wyczyść resetuj anuluj usuń \
    отмена сбросить очистить удалить 取消 重置 清除 清空 キャンセル リセット クリア 취소 초기화";

/// And of those that do anything else but end a form.
const ELSE: &str = "\
    back previous next skip find filter sort show hide view preview see browse choose select \
    upload attach edit change copy print download share save draft chat menu close login calculate \
    check verify validate minus increase decrease more less learn read accept decline reject allow \
    settings preferences language directions calendar picker toggle play pause mute retry refresh \
    reload scan password code another later add home \
    zurück finden filtern sortieren anzeigen ausblenden ansehen vorschau durchsuchen auswählen \
    wählen hochladen anhängen bearbeiten ändern kopieren drucken herunterladen teilen speichern \
    entwurf schließen öffnen einloggen berechnen prüfen mehr weniger akzeptieren ablehnen \
    einstellungen später hinzufügen \
    atrás volver anterior filtrar ordenar mostrar ocultar ver vista examinar elegir seleccionar \
    subir adjuntar editar cambiar copiar imprimir descargar compartir guardar borrador cerrar \
    abrir calcular comprobar verificar más menos aceptar rechazar ajustes configuración añadir \
    agregar \
    retour précédent filtrer trier afficher masquer voir aperçu parcourir choisir sélectionner \
    téléverser joindre modifier changer copier imprimer télécharger partager enregistrer brouillon \
    fermer ouvrir calculer vérifier moins accepter refuser paramètres ajouter \
    indietro precedente filtra mostra nascondi vedi visualizza anteprima sfoglia scegli seleziona \
    carica allega modifica cambia copia stampa scarica condividi salva bozza chiudi apri accedi \
    calcola controlla verifica meno accetta rifiuta impostazioni aggiungi \
    voltar visualizar escolher selecionar carregar anexar alterar baixar partilhar compartilhar \
    salvar rascunho fechar mais aceitar rejeitar recusar configurações adicionar \
    terug vorige filteren sorteren tonen verbergen bekijken voorbeeld bladeren kiezen selecteren \
    uploaden bijvoegen bewerken wijzigen kopiëren afdrukken downloaden delen opslaan concept \
    sluiten openen inloggen berekenen controleren meer minder accepteren weigeren instellingen \
    toevoegen \
    wstecz poprzedni filtruj sortuj pokaż ukryj zobacz podgląd przeglądaj wybierz załącz edytuj \
    zmień kopiuj drukuj pobierz udostępnij zapisz szkic zamknij otwórz zaloguj oblicz sprawdź \
    więcej mniej akceptuj odrzuć ustawienia dodaj \
    назад сохранить закрыть войти 返回 上一步 保存 关闭 登录 戻る 閉じる ログイン 뒤로 저장 닫기 로그인";

/// And these, if a button says no more than that: "Details", but not "Confirm
/// details".
const ALONE: &str = "\
    go details info information help call open map top today tomorrow plus x en de es fr it pt nl pl \
    english deutsch español français italiano português nederlands polski";

/// The same in more than one word.
const PHRASES: [&str; 7] = [
    "start over",
    "log in",
    "sign in",
    "call us",
    "contact us",
    "to top",
    "my location",
];

/// What ends a form, for all that.
const ENDS: [&str; 5] = ["check in", "check out", "add me", "add my", "add us"];

/// What goes on with a form, and does not send it.
const ON: &str = "\
    next continue proceed weiter fortfahren siguiente continuar suivant continuer poursuivre \
    avanti continua prosegui avançar seguinte próximo volgende verder doorgaan następny dalej \
    kontynuuj nästa fortsätt næste neste fortsett далее продолжить 下一步 继续 次へ 続ける 다음 계속";

/// The same in more than one word.
const GOES_ON: [&str; 4] = ["go on", "move on", "carry on", "keep going"];

/// And what only keeps something in an app.
const KEEPS: &str = "\
    update create new insert ok done set enable disable generate export import run start stop test \
    aktualisieren erstellen anlegen neu actualizar crear nuevo mettre créer nouveau aggiorna crea \
    nuovo atualizar criar novo bijwerken aanmaken nieuw aktualizuj utwórz nowy";

/// Whom a form is about: it goes to somebody.
const DETAILS: &str = "\
    email mail phone telephone tel mobile surname firstname lastname address street postcode zip \
    telefon handy mobil vorname nachname adresse anschrift straße plz \
    correo teléfono móvil apellido apellidos dirección calle \
    courriel téléphone portable prénom rue \
    telefono cellulare cognome indirizzo cap \
    telefone celular telemóvel sobrenome apelido morada endereço \
    telefoon achternaam voornaam adres straat postcode \
    nazwisko imię ulica";

/// The same, if a field is called no more than that. Files have names, too.
const NAMES: [&str; 16] = [
    "name",
    "your name",
    "full name",
    "your full name",
    "first name",
    "last name",
    "ihr name",
    "vollständiger name",
    "nombre",
    "nombre completo",
    "nom",
    "nom complet",
    "nome",
    "nome completo",
    "naam",
    "imię i nazwisko",
];

type Keys = LazyLock<HashSet<String>>;

fn keys(words: &str) -> HashSet<String> {
    words.split_whitespace().map(label_key).collect()
}

fn has(said: &str, of: &HashSet<String>) -> bool {
    label_key(said).split(' ').any(|w| of.contains(w))
}

/// Whether one of these phrases is in `said`.
fn says(said: &str, phrases: &[&str]) -> bool {
    let key = format!(" {} ", label_key(said));
    phrases.iter().any(|p| key.contains(&format!(" {p} ")))
}

/// Whether a button called `label` takes back what was done, or takes something
/// away. It leads to no form, and it ends none.
pub fn undoes(label: &str) -> bool {
    static WORDS: Keys = LazyLock::new(|| keys(UNDOES));
    has(label, &WORDS)
}

/// Whether a button called `label` can be the one that ends a form.
pub fn may_end(label: &str) -> bool {
    static WORDS: Keys = LazyLock::new(|| keys(ELSE));
    static ONLY: Keys = LazyLock::new(|| keys(ALONE));
    let key = label_key(label);
    let is_else = has(label, &WORDS) || ONLY.contains(&key) || says(label, &PHRASES);
    key.chars().any(char::is_alphabetic)
        && (says(label, &ENDS) || !is_else)
        && !undoes(label)
        && !names_a_search(label)
}

/// Whether a button called `label`, right after a form with somebody's details,
/// sends that to somebody, for all one can tell. Not "Continue", "Create" or
/// "Update": the next step, and what an address book has.
pub fn may_send(label: &str) -> bool {
    static WORDS: Keys = LazyLock::new(|| [keys(ON), keys(KEEPS)].into_iter().flatten().collect());
    let key = label_key(label);
    // "Go on to step 2", but not "Go on the waiting list"
    let goes_on = |on: &&str| key == **on || key.starts_with(&format!("{on} to "));
    let is_of_an_app = has(label, &WORDS)
        || GOES_ON.iter().any(goes_on)
        || any_phrase(label, COMMITS_NOTHING_WORDS);
    may_end(label) && (says(label, &ENDS) || !is_of_an_app)
}

/// Whether a field called `label` asks for details of somebody.
pub fn asks_for_details(label: &str) -> bool {
    static WORDS: Keys = LazyLock::new(|| keys(DETAILS));
    static ALL: Keys = LazyLock::new(|| NAMES.iter().map(|n| label_key(n)).collect());
    // "Full name *", "Name (required)"
    let name = label.split(['*', '(', ':']).next().unwrap_or_default();
    has(label, &WORDS) || ALL.contains(&label_key(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_tells_what_ends_no_form() {
        for label in [
            "Dispatch Request",
            "Transmit Application",
            "Get My Free Quote",
            "Finalize Registration",
            "Confirm Attendance",
            "Process Return",
            "Join the Club",
            "Book Party Now",
            "Confirmar Inscripción",
            "Signaler la perte",
            "Antrag einreichen",
            "Check in",
            "Add me to the list",
            "Go on the waiting list",
        ] {
            assert!(may_end(label) && may_send(label), "{label}");
        }
        for label in [
            "Clear form",
            "Cancel",
            "Formular leeren",
            "Save draft",
            "Back",
            "Upload a file",
            "Add another guest",
            "Choose date",
            "Details",
            "Log in",
            "Search",
            "+",
            "",
        ] {
            assert!(!may_end(label) && !may_send(label), "{label}");
        }
        for label in [
            "Continue",
            "Weiter",
            "Go on",
            "Move on to payment",
            "Create",
            "Update profile",
            "Generate report",
            "Apply filters",
            "OK",
        ] {
            assert!(may_end(label) && !may_send(label), "{label}");
        }
    }

    #[test]
    fn a_form_about_somebody_asks_for_a_name_or_an_address() {
        for label in [
            "Name",
            "Full Name *",
            "Your name (required)",
            "E-mail",
            "Email Address",
            "Contact phone",
            "Telefonnummer / Telefon",
            "Correo electrónico",
            "Prénom",
        ] {
            assert!(asks_for_details(label), "{label}");
        }
        for label in [
            "Project name",
            "File name",
            "Frame rate",
            "Title",
            "Guests",
            "Date",
            "",
        ] {
            assert!(!asks_for_details(label), "{label}");
        }
    }
}
