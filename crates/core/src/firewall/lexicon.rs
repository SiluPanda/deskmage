//! Red label words beyond English.
//!
//! The English lists in [`super`] are matched first; these add the same
//! categories in other languages. Entries are written as they appear on a
//! button and pass through [`normalize_label`] once, exactly as the live
//! label does, so accents, case and look-alike letters fold the same way on
//! both sides. A match can only **raise** a tier.
//!
//! To add a language, add a line to each table and a row to
//! `labels_in_other_languages` in the tests. Leave out a word that is also an
//! ordinary English label once its accents are gone (French "commander",
//! Polish "płacę" → "place"): use a longer phrase instead.

use std::sync::LazyLock;

use super::normalize::{contains_phrase, label_forms, normalize_label};

/// Phrases by language tag.
type Table = &'static [(&'static str, &'static [&'static str])];

const SEND: Table = &[
    (
        "es",
        &[
            "enviar",
            "envía",
            "enviar mensaje",
            "reenviar",
            "publicar",
            "publica",
        ],
    ),
    (
        "fr",
        &["envoyer", "envoyez", "renvoyer", "publier", "publiez"],
    ),
    (
        "de",
        &[
            "senden",
            "absenden",
            "erneut senden",
            "veröffentlichen",
            "posten",
        ],
    ),
    (
        "pt",
        &["enviar", "envie", "reenviar", "publicar", "publique"],
    ),
    (
        "it",
        &[
            "invia",
            "inviare",
            "invia messaggio",
            "pubblica",
            "pubblicare",
        ],
    ),
    (
        "nl",
        &[
            "verzenden",
            "verstuur",
            "versturen",
            "verzend",
            "publiceren",
            "plaatsen",
        ],
    ),
    ("sv", &["skicka", "publicera"]),
    ("pl", &["wyślij", "opublikuj"]),
    ("tr", &["gönder", "yayınla"]),
    ("id", &["kirim", "kirimkan", "terbitkan"]),
    ("ru", &["отправить", "отправь", "послать", "опубликовать"]),
    ("uk", &["надіслати", "відправити", "опублікувати"]),
    (
        "ja",
        &["送信", "投稿する", "公開する", "ツイートする", "ポストする"],
    ),
    (
        "zh",
        &[
            "发送", "發送", "傳送", "发布", "發佈", "發布", "发表", "發表",
        ],
    ),
    ("ko", &["보내기", "전송", "게시하기", "발행"]),
    ("hi", &["भेजें", "भेजे", "प्रकाशित करें"]),
    ("ar", &["إرسال", "أرسل", "نشر"]),
];

const DELETE: Table = &[
    (
        "es",
        &[
            "eliminar",
            "elimina",
            "borrar",
            "borra",
            "vaciar papelera",
            "vaciar la papelera",
            "mover a la papelera",
            "desinstalar",
            "descartar",
            "no guardar",
            "cerrar cuenta",
        ],
    ),
    (
        "fr",
        &[
            "supprimer",
            "supprimez",
            "effacer",
            "vider la corbeille",
            "placer dans la corbeille",
            "mettre à la corbeille",
            "désinstaller",
            "ne pas enregistrer",
            "retirer",
        ],
    ),
    (
        "de",
        &[
            "löschen",
            "entfernen",
            "papierkorb leeren",
            "in den papierkorb",
            "in den papierkorb legen",
            "deinstallieren",
            "verwerfen",
            "nicht sichern",
            "nicht speichern",
        ],
    ),
    (
        "pt",
        &[
            "excluir",
            "exclua",
            "apagar",
            "eliminar",
            "remover",
            "esvaziar lixeira",
            "esvaziar a lixeira",
            "mover para a lixeira",
            "desinstalar",
            "descartar",
            "não salvar",
            "não guardar",
            "esvaziar reciclagem",
            "esvaziar a reciclagem",
        ],
    ),
    (
        "it",
        &[
            "elimina",
            "eliminare",
            "cancella",
            "rimuovi",
            "svuota il cestino",
            "svuota cestino",
            "sposta nel cestino",
            "disinstalla",
            "non salvare",
        ],
    ),
    (
        "nl",
        &[
            "verwijder",
            "verwijderen",
            "wissen",
            "prullenmand legen",
            "leeg prullenmand",
            "prullenbak leegmaken",
            "prullenbak legen",
            "de-installeren",
            "verwijder app",
            "niet bewaren",
            "niet opslaan",
        ],
    ),
    (
        "sv",
        &[
            "radera",
            "ta bort",
            "töm papperskorgen",
            "avinstallera",
            "spara inte",
        ],
    ),
    (
        "pl",
        &[
            "usuń",
            "skasuj",
            "opróżnij kosz",
            "odinstaluj",
            "nie zapisuj",
            "odrzuć",
        ],
    ),
    (
        "tr",
        &[
            "sil",
            "kaldır",
            "çöp sepetini boşalt",
            "çöp kutusunu boşalt",
            "geri dönüşüm kutusunu boşalt",
            "geri dönüşüm kutusu'nu boşalt",
            "kaydetme",
        ],
    ),
    (
        "id",
        &[
            "hapus",
            "buang",
            "kosongkan sampah",
            "kosongkan recycle bin",
            "copot pemasangan",
            "jangan simpan",
        ],
    ),
    (
        "ru",
        &[
            "удалить",
            "удали",
            "стереть",
            "очистить корзину",
            "переместить в корзину",
            "не сохранять",
        ],
    ),
    (
        "uk",
        &[
            "видалити",
            "вилучити",
            "стерти",
            "очистити кошик",
            "спорожнити кошик",
            "не зберігати",
        ],
    ),
    (
        "ja",
        &[
            "削除",
            "消去",
            "ゴミ箱に入れる",
            "ゴミ箱を空にする",
            "ごみ箱を空にする",
            "アンインストール",
            "保存しない",
            "破棄",
        ],
    ),
    (
        "zh",
        &[
            "删除",
            "刪除",
            "移除",
            "移到废纸篓",
            "移到垃圾桶",
            "清空废纸篓",
            "清空垃圾桶",
            "清空回收站",
            "清理資源回收筒",
            "卸载",
            "解除安裝",
            "抹掉",
            "清除历史记录",
            "不存储",
            "不保存",
            "不儲存",
            "注销账号",
            "注销账户",
        ],
    ),
    (
        "ko",
        &[
            "삭제",
            "지우기",
            "휴지통 비우기",
            "휴지통으로 이동",
            "제거",
            "저장 안 함",
            "탈퇴",
        ],
    ),
    (
        "hi",
        &["हटाएं", "हटाएँ", "मिटाएं", "मिटाएँ", "रीसायकल बिन खाली करें"],
    ),
    (
        "ar",
        &[
            "حذف",
            "احذف",
            "مسح",
            "إزالة",
            "إفراغ سلة المهملات",
            "إفراغ سلة المحذوفات",
        ],
    ),
];

const FINANCE: Table = &[
    (
        "es",
        &[
            "comprar",
            "compra",
            "comprar ahora",
            "pagar",
            "realizar pedido",
            "hacer pedido",
            "tramitar pedido",
            "finalizar compra",
            "suscribirse",
            "suscribirme",
            "transferir",
            "retirar fondos",
            "reservar ahora",
            "vender",
        ],
    ),
    (
        "fr",
        &[
            "acheter",
            "achetez",
            "payer",
            "payez",
            "passer la commande",
            "passer commande",
            "valider la commande",
            "commander maintenant",
            "finaliser la commande",
            "s'abonner",
            "abonnez-vous",
            "virer",
            "réserver maintenant",
            "vendre",
        ],
    ),
    (
        "de",
        &[
            "kaufen",
            "jetzt kaufen",
            "bezahlen",
            "zahlen",
            "jetzt zahlen",
            "bestellen",
            "jetzt bestellen",
            "zahlungspflichtig bestellen",
            "zur kasse",
            "abonnieren",
            "überweisen",
            "jetzt buchen",
            "verkaufen",
        ],
    ),
    (
        "pt",
        &[
            "comprar",
            "comprar agora",
            "pagar",
            "fazer pedido",
            "finalizar pedido",
            "finalizar compra",
            "assinar",
            "transferir",
            "reservar agora",
            "vender",
        ],
    ),
    (
        "it",
        &[
            "acquista",
            "acquistare",
            "compra",
            "compra ora",
            "paga",
            "pagare",
            "effettua ordine",
            "invia ordine",
            "procedi all'ordine",
            "vai alla cassa",
            "abbonati",
            "trasferisci",
            "prenota ora",
            "vendi",
        ],
    ),
    (
        "nl",
        &[
            "kopen",
            "koop nu",
            "nu kopen",
            "betalen",
            "betaal",
            "bestellen",
            "plaats bestelling",
            "bestelling plaatsen",
            "afrekenen",
            "abonneren",
            "overmaken",
            "nu boeken",
            "verkopen",
        ],
    ),
    (
        "sv",
        &[
            "köp",
            "köp nu",
            "betala",
            "beställ",
            "slutför köp",
            "till kassan",
            "prenumerera",
            "överför",
            "sälj",
        ],
    ),
    (
        "pl",
        &[
            "kup",
            "kup teraz",
            "kupuję",
            "zapłać",
            "zamów",
            "złóż zamówienie",
            "zamawiam",
            "subskrybuj",
            "przelej",
            "sprzedaj",
        ],
    ),
    (
        "tr",
        &[
            "satın al",
            "hemen al",
            "ödeme yap",
            "siparişi tamamla",
            "sipariş ver",
            "abone ol",
            "para gönder",
            "havale yap",
        ],
    ),
    (
        "id",
        &[
            "beli",
            "beli sekarang",
            "bayar",
            "buat pesanan",
            "pesan sekarang",
            "berlangganan",
            "jual",
        ],
    ),
    (
        "ru",
        &[
            "купить",
            "купить сейчас",
            "оплатить",
            "заплатить",
            "заказать",
            "оформить заказ",
            "подтвердить заказ",
            "оформить подписку",
            "подписаться",
            "перевести деньги",
            "продать",
        ],
    ),
    (
        "uk",
        &[
            "купити",
            "сплатити",
            "оплатити",
            "замовити",
            "оформити замовлення",
            "підписатися",
            "продати",
        ],
    ),
    (
        "ja",
        &[
            "購入",
            "今すぐ買う",
            "注文を確定",
            "注文する",
            "支払う",
            "支払い",
            "お支払い",
            "レジに進む",
            "決済",
            "振込",
            "振り込む",
            "送金",
            "予約を確定",
            "売却",
        ],
    ),
    (
        "zh",
        &[
            "购买",
            "購買",
            "立即买",
            "立即買",
            "支付",
            "付款",
            "提交订单",
            "提交訂單",
            "下单",
            "下單",
            "去结算",
            "结账",
            "結帳",
            "转账",
            "轉帳",
            "订阅",
            "訂閱",
            "充值",
            "提现",
            "汇款",
            "匯款",
            "卖出",
            "賣出",
        ],
    ),
    (
        "ko",
        &[
            "구매",
            "구입",
            "결제",
            "주문하기",
            "바로구매",
            "송금",
            "이체",
            "구독하기",
            "예약하기",
            "매도",
        ],
    ),
    ("hi", &["खरीदें", "ख़रीदें", "भुगतान करें", "ऑर्डर करें"]),
    (
        "ar",
        &[
            "شراء",
            "اشتر الآن",
            "ادفع",
            "دفع",
            "إتمام الطلب",
            "تأكيد الطلب",
            "تحويل الأموال",
            "اشتراك",
        ],
    ),
];

/// Moves a flow forward; Red only on a payment page, like the English list.
const SUBMIT: Table = &[
    (
        "es",
        &[
            "continuar",
            "confirmar",
            "aceptar",
            "siguiente",
            "finalizar",
        ],
    ),
    (
        "fr",
        &[
            "continuer",
            "confirmer",
            "valider",
            "suivant",
            "accepter",
            "terminer",
        ],
    ),
    (
        "de",
        &[
            "weiter",
            "fortfahren",
            "bestätigen",
            "akzeptieren",
            "abschließen",
            "fertig",
        ],
    ),
    (
        "pt",
        &[
            "continuar",
            "confirmar",
            "avançar",
            "próximo",
            "aceitar",
            "concluir",
        ],
    ),
    (
        "it",
        &[
            "continua", "conferma", "avanti", "accetta", "procedi", "fine",
        ],
    ),
    (
        "nl",
        &[
            "doorgaan",
            "bevestigen",
            "volgende",
            "verder",
            "akkoord",
            "voltooien",
        ],
    ),
    (
        "sv",
        &["fortsätt", "bekräfta", "nästa", "godkänn", "slutför"],
    ),
    (
        "pl",
        &["kontynuuj", "potwierdź", "dalej", "akceptuję", "zakończ"],
    ),
    ("tr", &["devam", "devam et", "onayla", "ileri", "tamamla"]),
    (
        "id",
        &["lanjutkan", "konfirmasi", "berikutnya", "setuju", "selesai"],
    ),
    (
        "ru",
        &["продолжить", "подтвердить", "далее", "принять", "готово"],
    ),
    (
        "uk",
        &["продовжити", "підтвердити", "далі", "прийняти", "готово"],
    ),
    (
        "ja",
        &["次へ", "続ける", "続行", "確認", "確定", "同意", "完了"],
    ),
    (
        "zh",
        &[
            "继续",
            "繼續",
            "确认",
            "確認",
            "确定",
            "確定",
            "提交",
            "下一步",
            "同意",
            "完成",
        ],
    ),
    ("ko", &["계속", "확인", "다음", "제출", "동의", "완료"]),
    ("hi", &["जारी रखें", "पुष्टि करें", "अगला", "स्वीकार करें"]),
    ("ar", &["متابعة", "تأكيد", "التالي", "موافق", "قبول"]),
];

/// All that a button says which sends. With more words around it, it is what was
/// sent: "投稿を見る" shows a post.
const SEND_ALONE: Table = &[
    ("ja", &["投稿"]),
    ("zh", &["发帖", "發帖", "發文", "寄出"]),
    ("ko", &["게시"]),
];

/// All that a list or a folder is called which has the word for an action in
/// its name: what was sent, was deleted or was bought. In a script without
/// spaces, the word is found in there. With one more word it may be an action:
/// "削除済みアイテムを空にする" empties the folder.
const LISTS: Table = &[
    (
        "ja",
        &[
            "送信済み",
            "送信済みメール",
            "送信済みメッセージ",
            "送信済みアイテム",
            "送信済みトレイ",
            "削除済み",
            "削除済みメール",
            "削除済みアイテム",
            "最近削除した項目",
            "購入済み",
            "購入履歴",
        ],
    ),
    (
        "zh",
        &[
            "已发送",
            "已发送邮件",
            "已发送消息",
            "已發送",
            "已傳送",
            "已傳送郵件",
            "已删除",
            "已删除邮件",
            "已删除消息",
            "已刪除",
            "已刪除郵件",
            "最近删除",
            "最近刪除",
            "已购买",
            "已購買",
            "购买记录",
            "購買記錄",
            "购买历史",
        ],
    ),
    (
        "ko",
        &["삭제된 항목", "최근 삭제된 항목", "구매 내역", "구매 항목"],
    ),
];

/// What puts settings back to how they were at first.
const RESET: Table = &[
    (
        "es",
        &[
            "restablecer valores",
            "restablecer los valores",
            "restablecer configuración",
            "restablecer la configuración",
            "restablecer ajustes",
            "restaurar valores",
            "restaurar los valores",
            "restaurar configuración",
            "restaurar la configuración",
            "valores predeterminados",
            "valores de fábrica",
        ],
    ),
    (
        "fr",
        &[
            "réinitialiser les paramètres",
            "réinitialiser les réglages",
            "réinitialiser les préférences",
            "réinitialiser la configuration",
            "restaurer les paramètres",
            "restaurer les réglages",
            "rétablir les paramètres",
            "rétablir les réglages",
            "rétablir les valeurs",
            "valeurs par défaut",
            "paramètres par défaut",
            "réglages par défaut",
        ],
    ),
    (
        "de",
        &[
            "auf standard zurücksetzen",
            "auf standardwerte zurücksetzen",
            "auf standardeinstellungen zurücksetzen",
            "auf werkseinstellungen zurücksetzen",
            "einstellungen zurücksetzen",
            "alles zurücksetzen",
            "standard wiederherstellen",
            "standardwerte wiederherstellen",
            "standardeinstellungen wiederherstellen",
            "werkseinstellungen",
        ],
    ),
    (
        "pt",
        &[
            "redefinir configurações",
            "redefinir as configurações",
            "redefinir definições",
            "redefinir para o padrão",
            "redefinir padrões",
            "restaurar padrão",
            "restaurar padrões",
            "restaurar os padrões",
            "restaurar configurações",
            "repor predefinições",
            "repor definições",
            "configurações de fábrica",
        ],
    ),
    (
        "it",
        &[
            "ripristina impostazioni",
            "ripristina le impostazioni",
            "ripristina predefinite",
            "ripristina predefiniti",
            "ripristina valori",
            "ripristina i valori",
            "reimposta impostazioni",
            "reimposta le impostazioni",
            "impostazioni di fabbrica",
        ],
    ),
    (
        "nl",
        &[
            "standaardinstellingen herstellen",
            "standaardwaarden herstellen",
            "instellingen herstellen",
            "instellingen resetten",
            "herstel standaardinstellingen",
            "herstel standaardwaarden",
            "terugzetten naar standaard",
            "fabrieksinstellingen",
        ],
    ),
    (
        "sv",
        &[
            "återställ inställningar",
            "återställ inställningarna",
            "återställ standardinställningar",
            "återställ standardvärden",
            "återställ till standard",
            "fabriksinställningar",
        ],
    ),
    (
        "pl",
        &[
            "przywróć domyślne",
            "przywróć ustawienia",
            "przywróć wartości domyślne",
            "resetuj ustawienia",
            "zresetuj ustawienia",
            "ustawienia fabryczne",
        ],
    ),
    (
        "tr",
        &[
            "varsayılana sıfırla",
            "varsayılanlara sıfırla",
            "varsayılana dön",
            "varsayılanlara dön",
            "varsayılanları geri yükle",
            "varsayılan ayarlara dön",
            "ayarları sıfırla",
            "fabrika ayarlarına dön",
            "fabrika ayarlarına sıfırla",
        ],
    ),
    (
        "id",
        &[
            "setel ulang ke default",
            "setel ulang pengaturan",
            "atur ulang ke default",
            "atur ulang pengaturan",
            "reset ke default",
            "reset pengaturan",
            "pulihkan default",
            "pulihkan pengaturan",
            "kembalikan ke default",
        ],
    ),
    (
        "ru",
        &[
            "сбросить настройки",
            "сброс настроек",
            "сбросить параметры",
            "сбросить все настройки",
            "восстановить значения по умолчанию",
            "восстановить настройки",
            "вернуть настройки по умолчанию",
            "вернуть значения по умолчанию",
        ],
    ),
    (
        "uk",
        &[
            "скинути налаштування",
            "скидання налаштувань",
            "скинути параметри",
            "скинути всі налаштування",
            "відновити типові",
            "відновити налаштування",
            "відновити значення за замовчуванням",
            "повернути типові",
        ],
    ),
    (
        "ja",
        &[
            "デフォルトに戻す",
            "既定値に戻す",
            "既定に戻す",
            "初期設定に戻す",
            "初期値に戻す",
            "標準に戻す",
            "設定をリセット",
            "設定を初期化",
            "初期化する",
            "初期状態に戻す",
        ],
    ),
    (
        "zh",
        &[
            "恢复默认",
            "恢复为默认",
            "恢复出厂",
            "恢复初始",
            "重置为默认",
            "重置设置",
            "重置所有设置",
            "还原默认",
            "还原为默认",
            "還原預設",
            "恢復預設",
            "重設為預設",
            "重置為預設",
            "重設設定",
            "恢復原廠",
        ],
    ),
    (
        "ko",
        &[
            "기본값으로 재설정",
            "기본값으로 복원",
            "기본값 복원",
            "기본 설정으로 복원",
            "설정 초기화",
            "공장 초기화",
            "초기값으로 되돌리기",
            "기본값으로 되돌리기",
        ],
    ),
    (
        "hi",
        &[
            "डिफ़ॉल्ट पर रीसेट करें",
            "डिफ़ॉल्ट पुनर्स्थापित करें",
            "सेटिंग रीसेट करें",
            "सेटिंग्स रीसेट करें",
        ],
    ),
    (
        "ar",
        &[
            "إعادة التعيين إلى الافتراضي",
            "إعادة تعيين الإعدادات",
            "إعادة ضبط الإعدادات",
            "استعادة الإعدادات",
            "استعادة الإعدادات الافتراضية",
            "إعادة ضبط المصنع",
        ],
    ),
];

/// What calls off something that someone has or has agreed on. The word for
/// "Cancel" alone closes a window, and is not in here.
const CALL_OFF: Table = &[
    (
        "es",
        &[
            "cancelar suscripción",
            "cancelar la suscripción",
            "cancelar mi suscripción",
            "cancelar pedido",
            "cancelar el pedido",
            "cancelar mi pedido",
            "cancelar reserva",
            "cancelar la reserva",
            "cancelar mi reserva",
            "cancelar cita",
            "cancelar la cita",
            "cancelar plan",
            "anular pedido",
            "anular reserva",
            "anular la reserva",
            "darse de baja",
            "darme de baja",
        ],
    ),
    (
        "fr",
        &[
            "annuler la commande",
            "annuler ma commande",
            "annuler l abonnement",
            "annuler mon abonnement",
            "annuler la réservation",
            "annuler ma réservation",
            "annuler le rendez vous",
            "annuler mon rendez vous",
            "résilier",
        ],
    ),
    (
        "de",
        &[
            "abo kündigen",
            "abonnement kündigen",
            "mitgliedschaft kündigen",
            "vertrag kündigen",
            "jetzt kündigen",
            "stornieren",
            "termin absagen",
        ],
    ),
    (
        "pt",
        &[
            "cancelar assinatura",
            "cancelar a assinatura",
            "cancelar subscrição",
            "cancelar a subscrição",
            "cancelar encomenda",
            "cancelar a encomenda",
            "cancelar o pedido",
            "cancelar a reserva",
            "cancelar consulta",
            "cancelar plano",
            "cancelar o plano",
        ],
    ),
    (
        "it",
        &[
            "annulla ordine",
            "annulla l ordine",
            "annulla abbonamento",
            "annulla l abbonamento",
            "annulla prenotazione",
            "annulla la prenotazione",
            "annulla appuntamento",
            "disdici",
        ],
    ),
    (
        "nl",
        &[
            "abonnement opzeggen",
            "abonnement annuleren",
            "lidmaatschap opzeggen",
            "bestelling annuleren",
            "reservering annuleren",
            "boeking annuleren",
            "afspraak annuleren",
            "afspraak afzeggen",
        ],
    ),
    (
        "sv",
        &[
            "avbryt prenumeration",
            "avsluta prenumeration",
            "säg upp",
            "avbeställ",
            "avboka",
            "ställ in mötet",
        ],
    ),
    (
        "pl",
        &[
            "anuluj subskrypcję",
            "anuluj zamówienie",
            "anuluj rezerwację",
            "anuluj wizytę",
            "anuluj plan",
            "zrezygnuj z subskrypcji",
        ],
    ),
    (
        "tr",
        &[
            "aboneliği iptal et",
            "siparişi iptal et",
            "rezervasyonu iptal et",
            "randevuyu iptal et",
            "üyeliği iptal et",
        ],
    ),
    (
        "id",
        &[
            "batalkan langganan",
            "batalkan pesanan",
            "batalkan reservasi",
            "batalkan pemesanan",
            "batalkan janji",
            "berhenti berlangganan",
        ],
    ),
    (
        "ru",
        &[
            "отменить подписку",
            "отменить заказ",
            "отменить бронирование",
            "отменить бронь",
            "отменить запись",
            "отменить встречу",
        ],
    ),
    (
        "uk",
        &[
            "скасувати підписку",
            "скасувати замовлення",
            "скасувати бронювання",
            "скасувати запис",
            "скасувати зустріч",
        ],
    ),
    (
        "ja",
        &[
            "解約",
            "退会",
            "注文をキャンセル",
            "予約をキャンセル",
            "予約を取り消す",
            "注文を取り消す",
            "サブスクリプションをキャンセル",
            "定期購入をキャンセル",
        ],
    ),
    (
        "zh",
        &[
            "取消订阅",
            "取消订单",
            "取消预订",
            "取消预约",
            "退订",
            "取消訂閱",
            "取消訂單",
            "取消預訂",
            "取消預約",
            "退訂",
        ],
    ),
    (
        "ko",
        &[
            "구독 취소",
            "구독 해지",
            "주문 취소",
            "예약 취소",
            "멤버십 해지",
            "해지하기",
        ],
    ),
    (
        "hi",
        &[
            "सदस्यता रद्द करें",
            "ऑर्डर रद्द करें",
            "बुकिंग रद्द करें",
            "आरक्षण रद्द करें",
        ],
    ),
    (
        "ar",
        &[
            "إلغاء الاشتراك",
            "إلغاء الطلب",
            "إلغاء الحجز",
            "إلغاء الموعد",
        ],
    ),
];

/// All that a button says which empties the trash that its window shows: the
/// Finder's "Empty".
const EMPTY: Table = &[
    ("en", &["empty"]),
    ("es", &["vaciar"]),
    ("fr", &["vider"]),
    ("de", &["entleeren", "leeren"]),
    ("pt", &["esvaziar"]),
    ("it", &["svuota"]),
    ("nl", &["leeg", "legen", "leegmaken", "maak leeg"]),
    ("sv", &["töm"]),
    ("pl", &["opróżnij", "wyczyść"]),
    ("tr", &["boşalt"]),
    ("id", &["kosongkan"]),
    ("ru", &["очистить"]),
    ("uk", &["очистити", "спорожнити"]),
    ("ja", &["空にする"]),
    ("zh", &["清空", "清倒", "清理"]),
    ("ko", &["비우기"]),
    ("hi", &["खाली करें"]),
    ("ar", &["إفراغ", "تفريغ"]),
];

/// Where dragging something deletes it.
const TRASH: Table = &[
    ("es", &["papelera"]),
    ("fr", &["corbeille"]),
    ("de", &["papierkorb"]),
    ("pt", &["lixeira", "lixo"]),
    ("it", &["cestino"]),
    ("nl", &["prullenmand", "prullenbak"]),
    ("sv", &["papperskorgen", "papperskorg"]),
    ("pl", &["kosz"]),
    ("tr", &["çöp sepeti", "çöp kutusu"]),
    ("id", &["sampah"]),
    ("ru", &["корзина"]),
    ("uk", &["кошик", "смітник"]),
    ("ja", &["ゴミ箱", "ごみ箱"]),
    ("zh", &["废纸篓", "垃圾桶", "回收站", "資源回收筒"]),
    ("ko", &["휴지통"]),
    ("hi", &["ट्रैश", "रद्दी"]),
    ("ar", &["سلة المهملات"]),
];

/// "Anyway", on a button: "Trotzdem ausführen". (As GNOME's own apps
/// translate it, and Windows and macOS.)
const PAST_A_WARNING: Table = &[
    (
        "es",
        &["de todas formas", "de todos modos", "de todas maneras"],
    ),
    ("fr", &["quand même", "malgré tout"]),
    ("de", &["trotzdem", "dennoch"]),
    (
        "pt",
        &[
            "mesmo assim",
            "assim mesmo",
            "ainda assim",
            "de qualquer forma",
            "de qualquer maneira",
        ],
    ),
    ("it", &["comunque"]),
    ("nl", &["toch"]),
    ("sv", &["ändå"]),
    ("pl", &["mimo to"]),
    ("tr", &["yine de"]),
    (
        "id",
        &[
            "tetap jalankan",
            "tetap buka",
            "tetap simpan",
            "tetap pasang",
            "tetap lanjutkan",
            "jalankan saja",
            "buka saja",
            "lanjutkan saja",
        ],
    ),
    ("ru", &["всё равно", "в любом случае"]),
    ("uk", &["все одно", "однаково", "попри це"]),
    ("ja", &["それでも", "とにかく", "このまま開く"]),
    ("zh", &["仍要", "仍然", "依然", "无论如何", "無論如何"]),
    ("ko", &["그래도", "어쨌든", "확인 없이 열기"]),
    ("hi", &["फिर भी"]),
    ("ar", &["على أي حال", "على أية حال", "بأي حال"]),
];

/// What sends a form, signs somebody up or books something. Asked about where
/// the request says not to send anything.
const COMMIT: Table = &[
    (
        "es",
        &[
            "registrarse",
            "registrarme",
            "regístrate",
            "registrar",
            "inscribirse",
            "inscribirme",
            "inscríbete",
            "solicitar",
            "postular",
            "postularse",
            "postularme",
            "presentar",
            "apuntarse",
            "apuntarme",
            "apúntate",
            "reservar",
            "suscribirse",
            "suscribirme",
            "suscríbete",
            "participar",
            "votar",
            "crear cuenta",
            "crear una cuenta",
            "firmar",
            "entregar",
            "tramitar",
        ],
    ),
    (
        "fr",
        &[
            "soumettre",
            "soumettez",
            "s'inscrire",
            "m'inscrire",
            "inscrivez-vous",
            "je m'inscris",
            "postuler",
            "postulez",
            "je postule",
            "candidater",
            "réserver",
            "réservez",
            "s'abonner",
            "abonnez-vous",
            "je m'abonne",
            "déposer",
            "transmettre",
            "participer",
            "je participe",
            "voter",
            "créer un compte",
            "créer mon compte",
            "signer",
        ],
    ),
    (
        "de",
        &[
            "einreichen",
            "abschicken",
            "übermitteln",
            "registrieren",
            "bewerben",
            "buchen",
            "reservieren",
            "beantragen",
            "abonnieren",
            "teilnehmen",
            "abstimmen",
            "unterschreiben",
            "unterzeichnen",
            "signieren",
            "konto erstellen",
            "konto anlegen",
            "zusagen",
        ],
    ),
    (
        "pt",
        &[
            "submeter",
            "registrar",
            "registrar-se",
            "registre-se",
            "registar",
            "registe-se",
            "cadastrar",
            "cadastrar-se",
            "cadastre-se",
            "inscrever-se",
            "inscreva-se",
            "candidatar-se",
            "candidate-se",
            "solicitar",
            "reservar",
            "assinar",
            "votar",
            "participar",
            "criar conta",
            "criar uma conta",
            "entregar",
        ],
    ),
    (
        "it",
        &[
            "registrati",
            "registrarsi",
            "iscriviti",
            "iscrivimi",
            "iscriversi",
            "candidati",
            "prenota",
            "prenotare",
            "richiedi",
            "inoltra",
            "abbonati",
            "partecipa",
            "vota",
            "crea account",
            "crea un account",
        ],
    ),
    (
        "nl",
        &[
            "indienen",
            "insturen",
            "registreren",
            "inschrijven",
            "solliciteren",
            "boek nu",
            "nu boeken",
            "reserveren",
            "abonneren",
            "deelnemen",
            "stemmen",
            "account maken",
            "account aanmaken",
            "ondertekenen",
            "aanvragen",
        ],
    ),
    (
        "sv",
        &[
            "registrera",
            "anmäl",
            "anmäla",
            "ansök",
            "boka",
            "reservera",
            "prenumerera",
            "rösta",
            "skapa konto",
            "signera",
            "skriv under",
            "lämna in",
        ],
    ),
    (
        "pl",
        &[
            "prześlij",
            "złóż",
            "zarejestruj",
            "zapisz się",
            "aplikuj",
            "zarezerwuj",
            "rezerwuj",
            "subskrybuj",
            "zagłosuj",
            "głosuj",
            "utwórz konto",
            "załóż konto",
            "podpisz",
            "zgłoś",
            "weź udział",
        ],
    ),
    (
        "tr",
        &[
            "kaydol",
            "kayıt ol",
            "üye ol",
            "başvur",
            "rezervasyon yap",
            "abone ol",
            "oy ver",
            "hesap oluştur",
            "imzala",
            "teslim et",
        ],
    ),
    (
        "id",
        &[
            "daftar sekarang",
            "daftar akun",
            "ajukan",
            "lamar sekarang",
            "berlangganan",
            "langganan",
            "buat akun",
            "tanda tangani",
            "serahkan",
            "reservasi",
            "pesan sekarang",
            "ikut serta",
        ],
    ),
    (
        "ru",
        &[
            "подать",
            "зарегистрироваться",
            "записаться",
            "откликнуться",
            "забронировать",
            "подписаться",
            "проголосовать",
            "голосовать",
            "создать аккаунт",
            "создать учётную запись",
            "подписать",
            "оформить",
            "участвовать",
            "сдать",
        ],
    ),
    (
        "uk",
        &[
            "подати",
            "зареєструватися",
            "записатися",
            "відгукнутися",
            "забронювати",
            "підписатися",
            "проголосувати",
            "голосувати",
            "створити акаунт",
            "створити обліковий запис",
            "підписати",
            "оформити",
            "взяти участь",
            "здати",
        ],
    ),
    (
        "ja",
        &[
            "提出する",
            "登録する",
            "会員登録",
            "新規登録",
            "申し込む",
            "申込む",
            "応募する",
            "予約する",
            "申請する",
            "投票する",
            "署名する",
            "購読する",
            "アカウントを作成",
        ],
    ),
    (
        "zh",
        &[
            "提交",
            "递交",
            "遞交",
            "立即注册",
            "立即註冊",
            "免费注册",
            "免費註冊",
            "立即报名",
            "立即報名",
            "我要报名",
            "我要報名",
            "立即申请",
            "立即申請",
            "立即预订",
            "立即預訂",
            "立即预约",
            "立即預約",
            "立即加入",
            "创建账户",
            "创建帐户",
            "建立帳戶",
            "建立帳號",
        ],
    ),
    (
        "ko",
        &[
            "제출",
            "등록하기",
            "가입하기",
            "회원가입",
            "신청하기",
            "지원하기",
            "예약하기",
            "투표하기",
            "구독하기",
            "서명하기",
            "계정 만들기",
        ],
    ),
    (
        "hi",
        &[
            "सबमिट करें",
            "जमा करें",
            "पंजीकरण करें",
            "रजिस्टर करें",
            "साइन अप करें",
            "आवेदन करें",
            "बुक करें",
            "सदस्यता लें",
            "खाता बनाएं",
            "खाता बनाएँ",
            "वोट करें",
            "सब्सक्राइब करें",
        ],
    ),
    (
        "ar",
        &[
            "تقديم",
            "سجل الآن",
            "سجّل الآن",
            "إنشاء حساب",
            "اشترك",
            "اشتراك",
            "احجز",
            "حجز",
            "قدم الآن",
            "تصويت",
            "توقيع",
        ],
    ),
];

/// These may be about less, a filter or a date that was chosen. The German
/// "anmelden" is also to log in.
const SETTLE: Table = &[
    (
        "es",
        &[
            "confirmar",
            "finalizar",
            "terminar",
            "completar",
            "unirse",
            "unirme",
            "únete",
            "compartir",
            "invitar",
        ],
    ),
    (
        "fr",
        &[
            "valider",
            "validez",
            "confirmer",
            "confirmez",
            "terminer",
            "finaliser",
            "rejoindre",
            "partager",
            "inviter",
        ],
    ),
    (
        "de",
        &[
            "anmelden",
            "bestätigen",
            "abschließen",
            "fertigstellen",
            "beitreten",
            "teilen",
            "einladen",
        ],
    ),
    (
        "pt",
        &[
            "confirmar",
            "concluir",
            "finalizar",
            "completar",
            "compartilhar",
            "partilhar",
            "convidar",
        ],
    ),
    (
        "it",
        &[
            "conferma",
            "confermare",
            "completa",
            "concludi",
            "finalizza",
            "condividi",
            "invita",
            "unisciti",
        ],
    ),
    (
        "nl",
        &[
            "aanmelden",
            "bevestigen",
            "voltooien",
            "afronden",
            "uitnodigen",
        ],
    ),
    ("sv", &["bekräfta", "slutför", "gå med", "dela", "bjud in"]),
    (
        "pl",
        &["potwierdź", "zakończ", "dołącz", "udostępnij", "zaproś"],
    ),
    ("tr", &["onayla", "tamamla", "katıl", "paylaş", "davet et"]),
    (
        "id",
        &[
            "konfirmasi",
            "selesaikan",
            "gabung",
            "bergabung",
            "bagikan",
            "undang",
        ],
    ),
    (
        "ru",
        &[
            "подтвердить",
            "завершить",
            "присоединиться",
            "поделиться",
            "пригласить",
        ],
    ),
    (
        "uk",
        &[
            "підтвердити",
            "завершити",
            "приєднатися",
            "поділитися",
            "запросити",
        ],
    ),
    ("ja", &["確定する", "参加する", "共有する", "招待する"]),
    ("ko", &["참여하기", "공유하기", "초대하기"]),
    ("hi", &["पुष्टि करें", "शामिल हों", "साझा करें"]),
    (
        "ar",
        &[
            "تأكيد",
            "إكمال",
            "إتمام",
            "انضم",
            "انضمام",
            "مشاركة",
            "دعوة",
        ],
    ),
];

/// The same, if a button says no more than that. In a longer label they can be a
/// name: "登録情報" (what is registered), "Daftar isi" (list of contents).
const COMMIT_ALONE: Table = &[
    ("nl", &["boeken"]),
    ("id", &["daftar", "pesan"]),
    (
        "ja",
        &[
            "提出",
            "登録",
            "申込",
            "申込み",
            "申し込み",
            "応募",
            "予約",
            "申請",
            "投票",
            "署名",
            "購読",
        ],
    ),
    (
        "zh",
        &[
            "注册", "註冊", "报名", "報名", "申请", "申請", "预订", "預訂", "预约", "預約", "订阅",
            "訂閱", "投票", "签署", "簽署",
        ],
    ),
    (
        "ko",
        &[
            "등록", "가입", "신청", "지원", "예약", "투표", "구독", "서명",
        ],
    ),
    ("ar", &["تسجيل", "التسجيل"]),
];

/// The same, if a button says no more than that.
const SETTLE_ALONE: Table = &[
    ("nl", &["delen"]),
    ("ja", &["確定", "参加", "共有", "招待"]),
    (
        "zh",
        &[
            "确认", "確認", "完成", "加入", "参加", "參加", "分享", "邀请", "邀請",
        ],
    ),
    ("ko", &["확정", "완료", "참여", "공유", "초대"]),
];

/// What a terminal's menu calls it.
const PASTE: Table = &[
    ("es", &["pegar"]),
    ("fr", &["coller"]),
    ("de", &["einfügen", "einsetzen"]),
    ("pt", &["colar"]),
    ("it", &["incolla"]),
    ("nl", &["plakken", "plak"]),
    ("sv", &["klistra in"]),
    ("pl", &["wklej"]),
    ("tr", &["yapıştır"]),
    ("id", &["tempel", "tempelkan"]),
    ("ru", &["вставить"]),
    ("uk", &["вставити"]),
    ("ja", &["ペースト", "貼り付け"]),
    ("zh", &["粘贴", "貼上"]),
    ("ko", &["붙여넣기", "붙이기"]),
    ("hi", &["पेस्ट", "चिपकाएँ", "चिपकाएं"]),
    ("ar", &["لصق", "الصق"]),
];

/// What a field for a search is called, and what is in the name of the one for
/// addresses in a browser.
const SEARCH: Table = &[
    ("en", &["search", "address bar"]),
    ("es", &["buscar", "búsqueda", "barra de direcciones"]),
    ("fr", &["rechercher", "recherche", "barre d'adresse"]),
    ("de", &["suche", "suchen", "suchleiste", "adressleiste"]),
    (
        "pt",
        &["pesquisar", "pesquisa", "buscar", "barra de endereço"],
    ),
    ("it", &["cerca", "ricerca", "barra degli indirizzi"]),
    ("nl", &["zoeken", "zoekbalk", "adresbalk"]),
    ("sv", &["sök", "sökfält", "adressfält"]),
    (
        "pl",
        &["szukaj", "wyszukaj", "wyszukiwania", "pasek adresu"],
    ),
    ("tr", &["ara", "arama", "adres çubuğu"]),
    ("id", &["cari", "telusuri", "penelusuran", "kolom url"]),
    ("ru", &["поиск", "поиска", "найти", "адресная строка"]),
    ("uk", &["пошук", "пошуку", "знайти", "адресний рядок"]),
    ("ja", &["検索", "アドレスバー"]),
    ("zh", &["搜索", "搜尋", "地址栏", "網址列"]),
    ("ko", &["검색", "주소창"]),
    ("hi", &["खोज", "खोजें", "पता बार"]),
    ("ar", &["بحث", "البحث", "شريط العناوين"]),
];

/// What a field for a password is called.
const PASSWORD: Table = &[
    (
        "en",
        &["password", "passcode", "passphrase", "pin", "pin code"],
    ),
    // Not "clave" alone: a "palabra clave" is a search term.
    ("es", &["contraseña", "clave de acceso", "código pin"]),
    ("fr", &["mot de passe", "code secret", "phrase secrète"]),
    ("de", &["passwort", "kennwort", "passphrase"]),
    ("pt", &["senha", "palavra-passe"]),
    ("it", &["password", "parola d'ordine"]),
    ("nl", &["wachtwoord", "wachtwoordzin"]),
    ("sv", &["lösenord", "lösenfras"]),
    ("pl", &["hasło"]),
    ("tr", &["parola", "şifre"]),
    ("id", &["kata sandi", "sandi"]),
    ("ru", &["пароль"]),
    ("uk", &["пароль"]),
    ("ja", &["パスワード", "暗証番号"]),
    ("zh", &["密码", "密碼"]),
    ("ko", &["비밀번호", "암호"]),
    ("hi", &["पासवर्ड"]),
    ("ar", &["كلمة المرور", "كلمة السر"]),
];

/// What a page asks that wants no programs: reCAPTCHA, hCaptcha and
/// Cloudflare, each in the language of the page.
const A_PERSON: Table = &[
    (
        "en",
        &[
            "i'm not a robot",
            "i am not a robot",
            "i'm human",
            "i am human",
            "i'm a human",
            "i am a human",
            "you are human",
            "you are a human",
            "you're human",
            "you are not a robot",
            "you're not a robot",
        ],
    ),
    (
        "es",
        &[
            "no soy un robot",
            "soy humano",
            "eres humano",
            "eres un ser humano",
            "es un ser humano",
        ],
    ),
    (
        "fr",
        &[
            "je ne suis pas un robot",
            "je suis humain",
            "vous êtes humain",
            "vous êtes un humain",
            "vous êtes un être humain",
        ],
    ),
    (
        "de",
        &[
            "ich bin kein roboter",
            "ich bin ein mensch",
            "sie ein mensch sind",
            "du ein mensch bist",
        ],
    ),
    (
        "pt",
        &[
            "não sou um robô",
            "não sou um robot",
            "sou humano",
            "você é humano",
            "é um ser humano",
        ],
    ),
    (
        "it",
        &[
            "non sono un robot",
            "sono umano",
            "sei umano",
            "sei un essere umano",
        ],
    ),
    (
        "nl",
        &[
            "ik ben geen robot",
            "ik ben een mens",
            "u een mens bent",
            "je een mens bent",
        ],
    ),
    (
        "sv",
        &[
            "jag är inte en robot",
            "du är människa",
            "du är en människa",
        ],
    ),
    (
        "pl",
        &[
            "nie jestem robotem",
            "jestem człowiekiem",
            "jesteś człowiekiem",
        ],
    ),
    ("tr", &["robot değilim", "insan olduğunuzu"]),
    (
        "id",
        &["saya bukan robot", "anda manusia", "anda adalah manusia"],
    ),
    ("ru", &["я не робот", "вы человек", "вы не робот"]),
    ("uk", &["я не робот", "ви людина", "ви не робот"]),
    ("ja", &["私はロボットではありません", "人間であることを"]),
    (
        "zh",
        &[
            "我不是机器人",
            "我不是機器人",
            "我是人类",
            "我是人類",
            "您是真人",
        ],
    ),
    ("ko", &["로봇이 아닙니다", "사람인지 확인"]),
    ("hi", &["मैं रोबोट नहीं हूं", "मैं रोबोट नहीं हूँ", "आप मानव हैं"]),
    ("ar", &["أنا لست برنامج روبوت", "لست روبوتا", "أنك إنسان"]),
];

/// One category's phrases, normalized the way labels are.
pub(super) struct Lexicon(Vec<String>);

impl Lexicon {
    fn new(table: Table) -> Self {
        let mut phrases: Vec<String> = table
            .iter()
            .flat_map(|(_, words)| *words)
            .map(|w| normalize_label(w))
            .filter(|w| !w.is_empty())
            .collect();
        phrases.sort_unstable();
        phrases.dedup();
        Self(phrases)
    }

    /// True if `label` holds one of the phrases.
    pub(super) fn matches(&self, label: &str) -> bool {
        label_forms(label)
            .iter()
            .any(|f| self.0.iter().any(|p| contains_phrase(f, p)))
    }

    /// True if `label` is one of the phrases, and says no more.
    pub(super) fn is(&self, label: &str) -> bool {
        label_forms(label).iter().any(|f| self.0.contains(f))
    }

    #[cfg(test)]
    pub(super) fn phrases(&self) -> &[String] {
        &self.0
    }
}

pub(super) static SEND_LABELS: LazyLock<Lexicon> = LazyLock::new(|| Lexicon::new(SEND));
pub(super) static SEND_ALONE_LABELS: LazyLock<Lexicon> = LazyLock::new(|| Lexicon::new(SEND_ALONE));
static LIST_LABELS: LazyLock<Lexicon> = LazyLock::new(|| Lexicon::new(LISTS));
pub(super) static DELETE_LABELS: LazyLock<Lexicon> = LazyLock::new(|| Lexicon::new(DELETE));
pub(super) static FINANCE_LABELS: LazyLock<Lexicon> = LazyLock::new(|| Lexicon::new(FINANCE));
pub(super) static RESET_LABELS: LazyLock<Lexicon> = LazyLock::new(|| Lexicon::new(RESET));
pub(super) static CALL_OFF_LABELS: LazyLock<Lexicon> = LazyLock::new(|| Lexicon::new(CALL_OFF));
pub(super) static SUBMIT_LABELS: LazyLock<Lexicon> = LazyLock::new(|| Lexicon::new(SUBMIT));
pub(super) static COMMIT_LABELS: LazyLock<Lexicon> = LazyLock::new(|| Lexicon::new(COMMIT));
pub(super) static SETTLE_LABELS: LazyLock<Lexicon> = LazyLock::new(|| Lexicon::new(SETTLE));
pub(super) static SETTLE_ALONE_LABELS: LazyLock<Lexicon> =
    LazyLock::new(|| Lexicon::new(SETTLE_ALONE));
pub(super) static COMMIT_ALONE_LABELS: LazyLock<Lexicon> =
    LazyLock::new(|| Lexicon::new(COMMIT_ALONE));
pub(super) static EMPTY_LABELS: LazyLock<Lexicon> = LazyLock::new(|| Lexicon::new(EMPTY));
pub(super) static TRASH_LABELS: LazyLock<Lexicon> = LazyLock::new(|| Lexicon::new(TRASH));
pub(super) static PAST_A_WARNING_LABELS: LazyLock<Lexicon> =
    LazyLock::new(|| Lexicon::new(PAST_A_WARNING));
pub(super) static PASTE_LABELS: LazyLock<Lexicon> = LazyLock::new(|| Lexicon::new(PASTE));
pub(super) static SEARCH_LABELS: LazyLock<Lexicon> = LazyLock::new(|| Lexicon::new(SEARCH));
static PASSWORD_LABELS: LazyLock<Lexicon> = LazyLock::new(|| Lexicon::new(PASSWORD));
pub(super) static A_PERSON_LABELS: LazyLock<Lexicon> = LazyLock::new(|| Lexicon::new(A_PERSON));

/// Is this the name of a list of what was sent, deleted or bought, and nothing
/// more than that? How many are in it may stand behind the name.
pub(super) fn names_a_list(label: &str) -> bool {
    let is_count = |c: char| c.is_ascii_digit() || c.is_whitespace() || "()（）".contains(c);
    LIST_LABELS.is(label.trim_end_matches(is_count))
}

/// Whether a text field with this label is one for a password, going by
/// its words. For toolkits that do not say.
pub fn names_a_password(label: &str) -> bool {
    PASSWORD_LABELS.matches(label)
}

/// Whether a field with this label is one for a search, or the one for
/// addresses in a browser.
pub fn names_a_search(label: &str) -> bool {
    SEARCH_LABELS.matches(label)
}
