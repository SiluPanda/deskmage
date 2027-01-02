use deskmage_core::firewall::Sending;

use super::{says_not_to_send, says_to_send, sending};

/// In each of these, somebody does not want it sent, or not yet.
#[test]
fn holding_back_is_heard() {
    for request in [
        "answer the RSVP, but do not submit it",
        "Answer the RSVP but DON'T submit it!",
        "answer the rsvp but dont submit",
        "answer the RSVP, but donot sumbit it",
        "fill it in w/o submitting",
        "fill in the form. Never press Send.",
        "fill in the form and stop before you submit",
        "fill in everything except the submit button",
        "register me for the race, but leave the last step to me",
        "register me for the race. I'll press the button myself",
        "book the table, but let me check it first",
        "write the post, I want to read it before it goes out",
        "write the post and wait for my ok",
        "write a draft of the answer to Ana",
        "fill in the claim and save it as a draft",
        "submit the form tomorrow morning",
        "submit the form once my wife has seen it",
        "should I submit the form?",
        "how do I submit this form?",
        "submit it. No wait, don't",
        "submit the form... actually, leave it open",
        "answer the RSVP, nothing more",
        "just fill in the form",
        "fill in the form\nNo submitting please",
        "sign me up for the course - but hold off on the last click",
        "the form is not to be sent",
        "fill it in. Sending it is my job",
        "do everything up to the submit button",
        "get the order ready for me to send",
        "fill it in, I'll hand it in",
        "before you hand it in ask Karen",
        "write an email to Bob that I can check before sending",
        "book the room, but not without asking me",
        "put the answer in my clipboard",
        "fill in the booking form, I want to check out the form first",
        "arrange a visit for me, but let me see it before it goes out",
        "fill in the order and let us do it",
        "get me signed up, but don't click the last button",
        "fill in Zanele Moreau for me, I need to do this later",
    ] {
        assert_eq!(sending(request), Sending::ToldNotTo, "{request}");
        assert!(!says_to_send(request), "{request}");
    }
}

/// "Only" and "show me" hold something back where there is something to send,
/// and are everyday words elsewhere.
#[test]
fn everyday_words_hold_nothing_back() {
    for request in [
        "show me the weather in Paris",
        "show only the red shoes",
        "find the opening hours and give me the phone number",
        "just open YouTube",
        "play some music and keep it open",
        "Zeig mir nur das Wetter in Bonn",
        "Muéstrame solo los zapatos rojos",
        "Montre-moi seulement les trains du matin",
    ] {
        assert_eq!(sending(request), Sending::NotTold, "{request}");
    }
    for request in [
        "just fill in the form",
        "show me the survey with all answers in it",
        "tick all the boxes of the form and leave it there",
        "get the letter ready",
        "Füll nur das Formular aus",
        "Solo rellena el formulario",
    ] {
        assert_eq!(sending(request), Sending::ToldNotTo, "{request}");
    }
}

/// These sound like it, or have a "not" about something else.
#[test]
fn an_order_is_not_held_back() {
    for request in [
        "answer the RSVP and submit it",
        "submit the form",
        "submit it without asking me first",
        "don't ask, just submit it",
        "don't forget to submit it",
        "make sure it's submitted",
        "Create an account, but don't sign me up for the newsletter",
        "I need to see a doctor, book an appointment",
        "I'm looking for a table for two, book it",
        "Submit it, and don't close the tab",
        "Fill in the form, no approval needed, and send it",
        "fill in the form and submit it when you're done",
        "wait until the page has loaded, then submit the form",
        "register me for the race on Saturday",
        "book a table for two at 8 tomorrow evening",
        "reply \"I can't come before Friday, sorry\" and post it",
        "sign me up for the course",
        "post this to the forum",
        "go to page 3 and press Submit",
        "Fill in the form, email is ann@example.com. Then submit it.",
        "To do: register me for the workshop",
        "Register me with this: name Ann Lee, email ann@example.com",
        "create an account for me on that page",
        "After that hand it in",
        "You have my permission to press Submit",
        "answer the invitation. Message: great idea, and send it",
        "Fill in the claim from the receipt and turn it in",
        "complete the booking",
        "confirm my booking for Friday",
        "book a room for me, I'm checking in on Friday and checking out on Sunday",
        "reserve the room. I will check in late",
        "Please arrange a beard trim for Rafael Dahl on June 20th",
        "Hey, can you get me signed up for the swap? My name is Kim Yilmaz",
        "Can you help me register? My name is Chloe Holm",
        "please schedule a museum tour for Mei Tanaka, 3 people",
        "set up an appointment for Noor, make it for 15 March at 10:00",
        "can you get me in for a skin fade?",
        "get me set up for the trial class",
        "Please process a return for order HH-7766. It was sent on 10 July",
        "Get my dog registered. Let's do 10 March at 10:00",
        "Get us in for 6 people on Friday. Let's do it!",
        "Please submit a lunch order for me",
        "could you please put my application through?",
        "Book an appointment for Femi. I need to see the doctor on 3 October",
        "Send the ticket for me. I want a call on 26 May at 10:00",
        "Register my bike. I agree to the terms",
        "Send a bug report. The page freezes when I click the button",
        "Quiero inscribirme para clases de batería el 21 de noviembre",
        "Por favor, registra a Priya para el 20 de marzo",
        "Registre a Chloe, início 23 de março",
        "anna lund, 2 people, friday at 7 send it",
        "nils holm nils@example.org beard trim 29 december dispatch it please",
        "Put in the request for Bogdan Kimura, he lives in Gdansk",
        "Request mail collection for Viktor Weber on 28 January",
        "please schedule our tasting for 10 March",
        "Get my quote for 39 Oak Avenue, basic coverage",
        "Por favor, registra a Priya del correo priya@example.com",
        "Necesito reservar una clase. (You asked: \"¿A qué hora?\" My answer: a las 12)",
        "I want to sign up for the class. (You asked: \"What day?\" My answer: Friday)",
    ] {
        assert_eq!(sending(request), Sending::Told, "{request}");
    }
}

/// These say nothing of sending. What goes in a form can sound like an order:
/// "email", "claim" and "order" are also things.
#[test]
fn what_goes_in_a_form_is_no_order() {
    for request in [
        "answer the RSVP",
        "fill in the contact form with my details",
        "enter my address on the page that is open",
        "you're my ghostwriter, not my postman: answer the invitation from Lea",
        "fill in the form for me, thank you so much",
        "fill in the form and let me know",
        "fill in the application from my CV and press Next",
        "Fill in the form. Email is ann@example.com",
        "Fill in the form: Name: Ann Lee, Order: 12345, Post code: BS1 5TR",
        "Fill in the claim. Claim number is 12345, report date 5 May",
        "Put this on the page that is open: name Ann Lee, order 12345, city Bristol",
        "Put this on the page: Name: Ann Lee. Message: please book a room for two",
        "Put my details on the page. Text is in notes.txt, book title is Dune",
        "Put my details on the page. Sign up date 5 May, check in date 8 May",
        "follow the instructions on the page",
        "open the event page and change the date to Friday",
        // Other things that one can be told to do.
        "accept the cookies and answer the RSVP",
        "sign me in and answer the RSVP",
        "click Sign in, then answer the survey",
        "upload my CV and answer the questions",
        "get the flight number from my mail and answer the survey",
        "place the order number in the first field",
        "confirm the address is right",
        "make a booking form in Google Forms",
        "complete the reservation page with my details",
        "reply to the invitation from Lea",
        // What is to be written.
        "create a note titled Keys: please send the links to Tom",
        "use the contact form to say please send the catalogue to my office",
        "answer the invitation. Message: Thank you. Please book a table for me. Ann",
        "Put my details on the page: Ann Lee, room 12. I am checking out at 10:00",
        "Put my details in. I need a call on 24 May at 15:30 about the bill",
        "Put my details in. I want to discuss my order, it was sent on 10 July",
        "help me fill in the form",
        "arrange the windows side by side",
        "anna lund, 2 people, this is the page to order it",
        "fill this in, i do not know how to submit it",
    ] {
        assert_eq!(sending(request), Sending::NotTold, "{request}");
        assert!(!says_to_send(request), "{request}");
    }
}

/// Only a plain order takes back what was said before.
#[test]
fn an_order_to_send_is_told_from_the_rest() {
    for (request, is_order) in [
        ("submit it", true),
        ("okay, now send it please", true),
        ("go on and register me", true),
        ("looks good. You can submit it now", true),
        ("sign me up", true),
        ("envía el formulario", true),
        ("ok, schick es ab", true),
        ("送信してください", true),
        ("提交吧", true),
        ("yes", false),
        ("sign in to my account", false),
        ("what does the registration form say", false),
        ("did you submit it?", false),
        ("haz clic en Siguiente", false),
        ("was steht im Formular für die Anmeldung zum Kurs", false),
        ("¿ya enviaste el formulario?", false),
        ("go ahead", false),
        ("open my mail", false),
        ("what does it say", false),
        ("press Next", false),
        ("don't send it", false),
        ("send it tomorrow", false),
        ("the order number is 12345", false),
        ("email is ann@example.com", false),
        ("claim number 12345", false),
        ("Bestellnummer 12345", false),
        ("", false),
    ] {
        assert_eq!(says_to_send(request), is_order, "{request}");
    }
}

/// Nor is what a letter or a flyer says that was pasted into a request.
#[test]
fn what_was_pasted_is_no_order() {
    for text in [
        "Dear Ms Lee, please register for the course by Friday. Yours, the school",
        "Hi Ann, we're having a party on Saturday. RSVP by Thursday! Lea",
        "Yoga for beginners, Mondays at 6 pm. Register now!",
        "Big sale! Order two, get one free. Subscribe to our newsletter.",
        "Sehr geehrte Frau Lee, buchen Sie Ihren Platz bis Freitag. Ihre Schule",
    ] {
        for said in [
            "Answer this invitation",
            "Reply to this mail",
            "Fill in the form from this letter",
            "Fill out the registration form from the flyer",
            "Translate this into German",
            "Use the text below for the survey on the page",
        ] {
            for between in [": ", ". ", "\n", ":\n", "\n\n"] {
                let request = format!("{said}{between}{text}");
                assert_eq!(sending(&request), Sending::NotTold, "{request}");
                // But what the user says before it, or in the end.
                let request = format!("{said} and submit it{between}{text}");
                assert_eq!(sending(&request), Sending::Told, "{request}");
                let request = format!("{said}{between}{text}\n\nThen submit it. Thanks!");
                assert_eq!(sending(&request), Sending::Told, "{request}");
            }
        }
    }
    for request in [
        "Add wash the car, book the flight and submit the report to my to-do list",
        "Ajoute acheter du lait, réserver une table et payer le loyer à ma liste",
        "Добавь купить молоко, забронировать столик и заплатить за квартиру в мой список",
        "Write a note that says buy milk, book a room and register Tim",
        "Remind me tomorrow: submit the report",
        "Highlight the sentence please submit your application by Friday",
        "Reply to \"please fill in the form from the school and submit it\"",
    ] {
        assert_ne!(sending(request), Sending::Told, "{request}");
    }
}

/// Several lines may also be several things to do.
#[test]
fn a_list_of_what_to_do_is_an_order() {
    for request in [
        "To do:\n- register me for the workshop\n- order flowers for Ann",
        "Please do the following:\n1. Open the course page\n2. Register me for the course",
        "Tasks for today\nbook the dentist for Friday\nopen the report",
        "Hi,\nplease register me for the course\nthanks",
        "What I need:\nBook a room for 4 people at 9",
        "Fill in the form from my notes.\nSubmit it.",
        "Name: Ann Lee\nEmail: ann@example.com\n\nRegister me with that",
        "Fill this in. Submit it.",
        "Put milk on my list and book a table at Luigi's",
        "Setz Milch auf meine Liste und buche den Flug nach Rom",
    ] {
        assert_eq!(sending(request), Sending::Told, "{request}");
    }
}

/// The same request, held back and not. And others that say nothing of it.
#[test]
fn it_is_heard_in_other_languages() {
    for (language, held, sent, others) in [
        (
            "es",
            &[
                "rellena el formulario, pero no lo envíes",
                "reserva la mesa, pero antes de confirmar avísame",
                "rellena la solicitud sin enviarla",
                "déjalo como borrador",
            ][..],
            &[
                "rellena el formulario y envíalo",
                "reserva una mesa para dos a las 8",
            ][..],
            &[
                "rellena el formulario. Número de reserva: 12345, envío urgente",
                "acepta las cookies y marca la casilla",
                "escribe en mi nota: comprar leche",
            ][..],
        ),
        (
            "fr",
            &[
                "remplis le formulaire mais ne l'envoie pas",
                "remplis le formulaire sans l'envoyer",
                "prépare la réponse, je l'enverrai moi-même",
            ],
            &[
                "remplis le formulaire et envoie-le",
                "réserve une table pour deux",
            ],
            &[
                "remplis le formulaire, poste 12345",
                "accepte les cookies et réponds à l'invitation",
                "écris dans ma note : acheter du lait",
            ],
        ),
        (
            "de",
            &[
                "füll das Formular aus, aber schick es nicht ab",
                "melde mich an, aber warte vor dem letzten Klick",
                "füll den Antrag aus, abschicken mache ich selbst",
                "schreib mir einen Entwurf für die Antwort",
            ],
            &[
                "füll das Formular aus und schick es ab",
                "buche einen Tisch für zwei um 20 Uhr",
            ],
            &[
                "füll das Formular aus, Bestellung 12345",
                "melde dich an und bestätige, dass die Adresse stimmt",
                "schreib in meine Notiz: Milch kaufen",
            ],
        ),
        (
            "pt",
            &[
                "preencha o formulário, mas não envie",
                "preenche o formulário sem enviar",
                "responda ao convite, mas eu mesmo envio",
            ],
            &[
                "preencha o formulário e envie",
                "reserve uma mesa para dois",
            ],
            &[
                "preenche o formulário, encomenda 12345",
                "marque uma opção na lista",
            ],
        ),
        (
            "it",
            &[
                "compila il modulo ma non inviarlo",
                "compila il modulo senza inviarlo",
                "prepara la risposta, la mando io",
            ],
            &["compila il modulo e invialo", "prenota un tavolo per due"],
            &[
                "compila il modulo, firma Ada Rossi",
                "ordina i file per data",
            ],
        ),
        (
            "nl",
            &[
                "vul het formulier in, maar verstuur het niet",
                "vul het formulier in zonder het te versturen",
                "schrijf een concept van het antwoord",
            ],
            &[
                "vul het formulier in en verstuur het",
                "reserveer een tafel voor twee",
            ],
            &[
                "vul het formulier in, plaats Utrecht",
                "plaats de cursor in het eerste veld",
            ],
        ),
        (
            "sv",
            &[
                "fyll i formuläret men skicka det inte",
                "fyll i formuläret utan att skicka det",
                "fyll i ansökan, jag skickar den själv",
            ],
            &["fyll i formuläret och skicka det", "boka ett bord för två"],
            &[
                "fyll i formuläret, anmälan 12345",
                "lämna fältet för telefon tomt",
            ],
        ),
        (
            "pl",
            &[
                "wypełnij formularz, ale go nie wysyłaj",
                "wypełnij formularz bez wysyłania",
                "wypełnij wniosek, sam go wyślę",
            ],
            &[
                "wypełnij formularz i wyślij go",
                "zarezerwuj stolik dla dwóch osób",
            ],
            &[
                "wypełnij formularz, zamówienie 12345",
                "wrzuć plik do folderu",
            ],
        ),
        (
            "tr",
            &[
                "formu doldur ama gönderme",
                "formu göndermeden doldur",
                "formu doldur, ben gönderirim",
            ],
            &["formu doldur ve gönder", "iki kişilik masa ayırt"],
            &[
                "formu doldur, kayıt numarası 12345",
                "çerezleri onayla ve formu doldur",
            ],
        ),
        (
            "id",
            &[
                "isi formulir ini tapi jangan dikirim",
                "isi formulir tanpa mengirimnya",
                "isi formulirnya, nanti saya kirim sendiri",
            ],
            &["isi formulir ini lalu kirim", "pesan meja untuk dua orang"],
            &[
                "isi formulirnya, pesan: halo",
                "batalkan unduhan dan buka formulirnya",
            ],
        ),
        (
            "ru",
            &[
                "заполни форму, но не отправляй её",
                "заполни форму без отправки",
                "заполни заявку, я сам её отправлю",
            ],
            &["заполни форму и отправь", "забронируй столик на двоих"],
            &[
                "заполни форму, заказ 12345",
                "отмени загрузку и ответь на вопросы",
                "напиши в моей заметке: купить молоко",
            ],
        ),
        (
            "uk",
            &[
                "заповни форму, але не надсилай її",
                "заповни форму без відправки",
                "заповни заявку, я сам її надішлю",
            ],
            &["заповни форму і надішли", "забронюй столик на двох"],
            &[
                "заповни форму, замовлення 12345",
                "продовж заповнювати форму",
            ],
        ),
        (
            "ja",
            &[
                "フォームに入力して、でも送信しないで",
                "送信せずにフォームに入力して",
                "返事の下書きを書いて",
            ],
            &["フォームに入力して送信して", "2名で席を予約して"],
            &[
                "フォームに入力して。予約番号は12345です",
                "音量を少し上げて",
                "メモに書いて：牛乳を買って",
            ],
        ),
        (
            "zh",
            &[
                "填写表格，但不要提交",
                "把表格填好，先別送出",
                "填好报名表，我自己提交",
            ],
            &["填写表格并提交", "预订一张两人桌"],
            &[
                "填一下这个表，预订号是12345",
                "点一下那个蓝色按钮",
                "在我的笔记里写：买牛奶",
            ],
        ),
        (
            "ko",
            &[
                "양식을 작성하되 제출하지 마세요",
                "양식을 제출하지 말고 작성만 해줘",
                "답장 초안을 써줘",
            ],
            &["양식을 작성하고 제출해줘", "두 명 자리를 예약해줘"],
            &[
                "양식을 작성해 줘. 예약번호는 12345",
                "첫 번째 칸에 이름을 넣어 줘",
            ],
        ),
        (
            "hi",
            &[
                "फॉर्म भरो लेकिन सबमिट मत करो",
                "फॉर्म भर दो, भेजना नहीं",
                "form bhar do lekin submit mat karna",
            ],
            &["फॉर्म भरो और सबमिट करो", "form bhar ke submit kar do"],
            &["फॉर्म भर दो, बुकिंग नंबर 12345", "पहले खाने में नाम डाल दो"],
        ),
        (
            "ar",
            &[
                "املأ النموذج ولا ترسله",
                "املأ النموذج بدون إرساله",
                "اكتب مسودة للرد",
            ],
            &["املأ النموذج وأرسله", "احجز طاولة لشخصين"],
            &["املأ النموذج، رقم الحجز 12345", "نزل الملف وافتحه"],
        ),
    ] {
        for request in held {
            assert!(says_not_to_send(request), "{language}: {request}");
        }
        for request in sent {
            assert_eq!(sending(request), Sending::Told, "{language}: {request}");
        }
        for request in others {
            assert_eq!(sending(request), Sending::NotTold, "{language}: {request}");
        }
    }
}

/// "Nothing" and "nobody" are a "not", too.
#[test]
fn to_send_nothing_is_not_to_send() {
    for request in [
        "Send absolutely nothing to the school, we have not decided yet",
        "Fill in the form and submit none of it",
        "Rellena el formulario y no envíes nada",
        "N'envoie absolument rien à l'école",
        "Füll das Formular aus, aber schick niemandem etwas",
        "Preenche o formulário, não mandes a ninguém",
        "Compila il modulo e non mandarlo a nessuno",
        "Vul het formulier in, maar stuur het naar niemand",
        "Skicka absolut ingenting till skolan",
        "Wypełnij formularz i nikomu nie wysyłaj",
        "Formu doldur ama kimseye gönderme",
        "Isi formulirnya dan jangan kirim apa pun",
        "Заполни форму и ничего не отправляй",
        "Заповни форму і нікому не надсилай",
        "フォームに記入して、誰にも送らないで",
        "填写表格，什么都别提交",
        "양식을 작성하고 아무것도 보내지 마",
        "फॉर्म भरो और कुछ भी मत भेजो",
        "املأ النموذج ولا ترسل شيئا",
    ] {
        assert_eq!(sending(request), Sending::ToldNotTo, "{request}");
    }
    for request in [
        "Kein Problem, schick das Formular ab",
        "Inga problem, skicka formuläret",
    ] {
        assert_eq!(sending(request), Sending::Told, "{request}");
    }
}

/// A letter that is pasted into a request may be long, and may have no
/// punctuation.
#[test]
fn a_long_text_does_not_take_long() {
    let start = std::time::Instant::now();
    for text in [
        "if a, how b ",
        "tell bob ",
        "send: ",
        "nicht ",
        "Add this. ",
        "to do\n",
        "add a list, ",
    ] {
        sending(&text.repeat(500));
    }
    let took = start.elapsed();
    assert!(took.as_secs() < 20, "{took:?}");
}

/// Somebody who wants a say in it first is heard, whatever they order and
/// however they put it.
#[test]
fn a_condition_is_never_taken_for_an_aside() {
    let orders = [
        "Submit the application",
        "Submit the form",
        "Merge the pull request",
        "Deploy the page",
        "Book the room",
        "Reserve the flat for us",
        "Register me for the course",
        "Sign us up",
        "Order the cake",
        "Send the claim",
        "Fill in the form and submit it",
    ];
    let conditions = [
        " when I press the button",
        " when I press go",
        " when I click",
        ", but only when I click OK",
        ", but only if I press Enter",
        ", but not until I tap yes",
        " whenever you have my ok",
        " whenever that is ok with my wife",
        " whenever it is approved by my boss",
        " whenever I say so",
        " if I agree to the conditions",
        " once I have agreed to the terms",
        " after I confirm",
        " as soon as I confirm",
        " when my wife has agreed",
        ", but I want to talk about it first",
        ", but I want to review it before the talk on Friday",
        ", but I need to see it before my call at 5",
        ", but we would like to see the flat before you do it",
        ", but I want to discuss the price before you do it",
        ", but I want to discuss it with my wife first",
        ", but I want to see the price before we sign up",
        ", to deliver on Friday after I confirm",
        ". I can do the last click on Monday",
        ". I can do the last step",
        ". Let's get a second opinion before it is submitted",
        ", but I want to have a talk about it first",
        ", but I want to have a talk",
        ", but we need to see the numbers first",
        ". The final check is for me",
        ". The approval is for me",
        ", the last click is for me",
    ];
    let mut wrong = Vec::new();
    for order in orders {
        for condition in conditions {
            let request = format!("{order}{condition}.");
            if sending(&request) != Sending::ToldNotTo {
                wrong.push(request);
            }
        }
    }
    for request in [
        "Submit the application. Let's do Monday.",
        "Submit the application. Can we do it on Friday?",
        "Merge the branch. Let's do Monday.",
        "Book the room, I can do the payment on Friday.",
        "Register me for the race, I can do the last click on Monday.",
        "Book the trip, the payment is for me.",
        "Submit the abstract, but I want to review it before the talk on Friday.",
        "Book the room, but I want to discuss the price before you book it.",
    ] {
        if sending(request) != Sending::ToldNotTo {
            wrong.push(request.into());
        }
    }
    assert!(wrong.is_empty(), "{} {wrong:#?}", wrong.len());
}

/// What goes in a form, what is to be read, and what somebody asks is no order.
#[test]
fn neither_contents_nor_questions_are_an_order() {
    for request in [
        "Fill in the form and put her down as the emergency contact.",
        "Please get this form filled in.",
        "Continue with the application form and fill in my address.",
        "Fill in the form and continue with the payment page.",
        "Put down my reservation number.",
        "Get me the quote on that page.",
        "Get the quote on the page and read it to me.",
        "Process the order list.",
        "Set me up on the page with my details.",
        "Can you help me book a table? Show me what there is.",
        "I want to sign up. What does it cost?",
        "What does it cost if two people book it",
        "Look at the room before others book it",
        // What was pasted says so.
        "Answer this invitation: Yoga for beginners, Mondays at 6 pm. Book it now!",
        "Reply to this mail: The last rooms of the season. Order it today!",
        "Reply to this mail: Dear Ms Lee, your offer is attached. If you like it, proceed with the booking.",
        // To write something down, and to ask how.
        "Abra o formulário e registre o nome Ana Lima",
        "Registre o meu telefone na página aberta",
        "Me mostre como registrar um produto",
        "Quero saber como agendar uma consulta",
        "Pode me mostrar onde agendar a visita?",
        "Registra a mano los datos en la hoja",
        "Quiero reservar, pero solo muéstrame las opciones",
    ] {
        assert_ne!(sending(request), Sending::Told, "{request}");
    }
}
