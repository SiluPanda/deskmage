//! What Chrome, Firefox and Safari call the fields of a date and of a time, in
//! the languages that they come in.
//!
//! They are from `ui/strings/ax_strings.grd` of Chromium, `datetimebox.ftl` of
//! Firefox and WebKit's `Localizable.strings`. A name that means one thing in
//! one language and another in the next is left out: Safari's hour in Ukrainian
//! is a year in Russian. A date that is not known fails, and one that is taken
//! for another would be written wrong.

use super::Part;

/// In small letters, with `|` between them.
pub(super) const NAMES: [(Part, &str); 7] = [
    (
        Part::Year,
        "year|年|rok|år|año|ano|tahun|année|година|an|anno|any|godina|jaar|leto|năm|\
         vuosi|yıl|év|έτος|год|рік|वर्ष|ปี|aasta|gads|jahr|metai|taon|বছর|년|baujahr|\
         연도|\
         שנה|سال|السنة|سنة الصنع|عام",
    ),
    (
        Part::Month,
        "month|mes|月|bulan|måned|mês|mois|месец|ay|hónap|kuukausi|lună|maand|mese|\
         mesec|mesiac|miesiąc|mjesec|monat|månad|měsíc|tháng|μήνας|месяц|місяць|\
         เดือน|월|buwan|kuu|mēnesis|महीना|মাস|mėnesis|mėnuo|माह|\
         חודש|شهر|ماه|الشهر",
    ),
    (
        Part::Week,
        "week|semana|週|주|uge|uke|vecka|woche|semaine|settimana|setmana|minggu|linggo|\
         tydzień|týden|týždeň|teden|tjedan|hét|hafta|viikko|nädal|nedēļa|savaitė|\
         săptămână|tuần|εβδομάδα|неделя|тиждень|седмица|недеља|हफ़्ता|সপ্তাহ|\
         สัปดาห์|周|星期|\
         שבוע|هفته|الأسبوع",
    ),
    (
        Part::Day,
        "day|dag|日|dia|día|dan|hari|день|diena|jour|den|deň|dzień|giorno|gün|nap|\
         ngày|päivä|tag|zi|ημέρα|दिन|วัน|일|araw|päev|дан|ден|দিন|\
         יום|روز|يوم|اليوم",
    ),
    (
        Part::Hour,
        "hour|hours|horas|hodiny|hora|jam|timer|小時|giờ|ore|saat|óra|ชั่วโมง|小时|\
         時間|시간|godziny|heure|heures|hores|sati|stundas|stunden|time|timmar|\
         tunnid|ure|uur|valandos|ώρες|години|сати|час|часы|घंटे|godzina|h|mga oras|\
         ora|orario|oras|oră|stunde|timme|tunnit|tunti|tuntia|ura|uren|ώρα|часове|\
         घंटा|ঘণ্টা|ঘন্টা|時|\
         שעות|ساعات|ساعت|שעה|ساعة",
    ),
    (
        Part::Minute,
        "minute|minutes|minutos|minuten|minutter|minuty|минути|分|分鐘|dakika|menit|\
         minit|minuter|minuti|minuts|minúty|perc|phút|λεπτά|минуты|मिनट|นาที|分钟|분|\
         min|minutid|minutės|minuutit|minūtes|хвилини|মিনিট|mga minuto|minuto|\
         minuuttia|хв|\
         דקות|دقائق|دقیقه|دقيقة",
    ),
    (
        Part::Half,
        "am/pm|pg/ptg|上午/下午|a.m./p.m.|de./du.|sa/ch|오전/오후|a. m./p. m.|\
         aamupäivä/iltapäivä|am / pm|ap/ip|doobeda/poobede|dop./pop.|dopo./odpo.|\
         dopoldne/popoldne|el/pl|f.m./e.m.|fm/em|iki pietų / po pietų|pg / p/m|\
         priekšpusdienā/pēcpusdienā|prijepodne/poslijepodne|rano/po południu|öö/ös|\
         π.μ./μ.μ.|πμ/μμ|д.п./п.п.|пр.об./сл.об.|пре подне/по подне|पूर्वाह्न/अपराह्न|\
         午前/午後|\
         ق.ظ/ب.ظ|ص\\م|صباحًا/مساءً",
    ),
];
