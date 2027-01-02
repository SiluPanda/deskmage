//! The same in other languages, in fewer words: a clause with both a word like
//! "not" and one that sends something, or a word that says so by itself.
//!
//! No native speaker has checked these. To add a language, add an entry and a
//! row to the tests. A `*` goes on in any way, and a `_` is a space.

use std::collections::HashMap;
use std::sync::LazyLock;

use super::{Gap, Word, before_the_answers, is};

/// What a language calls it.
struct Language {
    /// Its small words, by which it is known. The same letters may be a word of
    /// another language: "no registration" is no Spanish.
    small: &'static str,
    /// Letters that only this one has.
    letters: &'static str,
    /// What begins a clause: "and", "but", "then".
    and: &'static str,
    /// "That". What it begins belongs to a "not" before it, "ich will nicht,
    /// dass du es abschickst", or else it is what a letter says.
    that: &'static str,
    /// What sounds like holding back, and is not: "do not forget", "without
    /// asking me". It is left out.
    asides: &'static str,
    not: &'static str,
    /// "Not" may also stand behind the verb: "schick es nicht ab". Where it
    /// never does, "order one without onions" is not held back.
    not_behind: bool,
    /// "I", where a sentence does without it unless it matters: "lo mando yo".
    me: &'static str,
    /// "Before", if it stands ahead of what sends: "before you send it", but not
    /// "send it before 5".
    before: &'static str,
    /// What sends something, signs somebody up, books or buys.
    send: &'static str,
    /// To press or click.
    press: &'static str,
    /// How one is told to: the forms of a verb. No nouns, since they are what a
    /// form asks for: "envíalo", but not "envío".
    order: &'static str,
    /// What may stand before that: "please", "can you".
    please: &'static str,
    /// What says so by itself: "myself", "ask me".
    signs: &'static str,
    /// The same, if no other clause orders to send something: "a draft", "we
    /// will decide".
    weak: &'static str,
    /// To fill in.
    fill: &'static str,
    /// What says so with that, if nothing is said of sending: "only".
    hints: &'static str,
    /// There is no space between words, or not in all places.
    unspaced: bool,
    /// What to do stands at the end of a clause, not at its beginning.
    verb_last: bool,
}

/// Without accents: people leave them out.
const LANGUAGES: &[Language] = &[
    // Spanish
    Language {
        small: "no si mas pero te ya esta este cuando el la los las un una del que por para con mi su lo al se es y de en a me",
        letters: "ñ",
        and: "y pero luego despues entonces",
        that: "que",
        asides: "no_olvid* no_te_olvid* sin_pregunt* sin_consult* sin_esper* sin_avis* no_hace_falta_que no_esper*",
        not: "no nunca sin tampoco ni jamas nadie nada evita evites",
        not_behind: false,
        me: "yo",
        before: "antes hasta",
        send: "colg* cuelg* online en_linea envi* mand* reenvi* public* post* sub* present* entreg* registr* inscri* \
               apunt* reserv* confirm* compr* pag* solicit* suscri* compart* contest* \
               respond* finaliz* firm* pid* encarg* tramit*",
        press: "puls* presion* apriet* clic* darle dale",
        order: "envia envial* enviam* enviase* enviar* envie enviel* enviem* manda mandal* mandam* mandase* \
                mandar* mande mandel* reenvia reenvial* reenviar* publica publical* publique publicar* \
                postea posteal* postear* presenta presental* presentar* entregal* entregar* entrega_el \
                entrega_la entrega_mi entrega_los registram* registran* registrem* inscribe inscribem* \
                inscriben* inscribel* inscriba inscribam* inscribir* apuntam* apuntan* reservam* reservan* \
                reserval* reservar* reserva_un* reserva_dos reserva_tres reserva_mesa reserva_el reserva_la \
                reserva_para reserve compram* compral* comprar* compra_un* compra_dos compra_tres compra_el \
                compra_la compra_los compra_las compre solicita solicital* solicite solicitar* suscribem* \
                suscriban* suscribel* suscriba suscribir* comparte compartel* comparta compartir* encarga \
                encargam* encargal* encargue encargar* tramita tramital* tramitar* vota votal* vote votar* \
                renueva renueval* renueve renovar* ponme_una_cita crea_una_cuenta creame_una_cuenta \
                finaliza_la_compra finaliza_el_pedido finaliza_la_reserva confirmalo confirmala \
                confirma_la_reserva confirma_mi_reserva confirma_la_cita confirma_mi_asistencia \
                confirma_la_inscripcion ponme_en_la_lista cancela_mi_suscripcion cancela_la_reserva \
                cancela_mi_reserva cancela_la_cita cancela_mi_cita acepta_la_invitacion pide_hora pide_cita \
                registra_a registra_al registre_a inscribe_al quiero_inscribirme quiero_registrarme \
                quiero_apuntarme quiero_reservar quiero_solicitar necesito_inscribirme necesito_registrarme \
                necesito_reservar quisiera_reservar quisiera_inscribirme haz_el_envio haz_la_reserva \
                haz_una_reserva haz_el_pedido haz_la_solicitud",
        please: "por_favor puedes podrias podes puede podria me nos ahora ya si vale ok quiero_que necesito_que",
        signs: "ultimo_paso ultima_pantalla ultimo_clic frena freno parate la_miro lo_miro un_ojo soy_yo antes_quiero hasta_donde me_cuentas me_lo_ensen* me_la_ensen* ensename* quiero_leer* quiero_ver* quiero_revis* quiero_mirar* yo_primero de_momento por_ahora por_el_momento todavia_no aun_no yo_mismo yo_misma visto_bueno mi_ok mi_aprobacion preguntame pregunteme avisame_antes espera espere esperate reviso revisarlo revisarla revise revisemos echarle un_vistazo dejame dejeme para_ahi detente",
        weak: "preparad* prepara preparame decid* pienso pensar pensarlo duda dudas dudando como_quedaria como_seria borrador borradores",
        fill: "rellen* complet* llen* cumpliment*",
        hints: "muestrame mostrame ensename solo solamente unicamente deja dejalo dejala",
        unspaced: false,
        verb_last: false,
    },
    // French
    Language {
        small: "ne pas je tu il elle nous vous si plus mais ca le la les des du un une que pour avec mon ma dans sur au est ce cette de et a me on en",
        letters: "œùû",
        and: "et puis ensuite mais alors",
        that: "que qu",
        asides: "n_oublie_pas n_oubliez_pas sans_me_demand* sans_demand* sans_attend* sans_hesit* pas_besoin_de_me",
        not: "ne n pas sans jamais ni surtout rien personne evite evitez aucun* nulle",
        not_behind: true,
        me: "",
        before: "avant",
        send: "en_ligne online envo* enver* soumet* soumiss* valid* publi* poste* posta* inscri* reserv* \
               confirm* achet* pay* command* partag* repond* transmet* transmis depos* \
               expedi* signe* signa* finalis* abonn* postul*",
        press: "cliqu* appuy*",
        order: "envoie envoies envoyer envoyez soumets soumettez soumettre validez valider publie publiez \
                publier poste_le poste_la poste_les poste_ce poste_cette poste_ca poste_un* poste_sur postez \
                poster inscris inscrivez inscrire reserve reservez reserver achete achetez acheter \
                commande_moi commande_nous commande_un* commande_deux commande_trois commande_le commande_la \
                commande_les commandez commander partage_le partage_la partage_les partage_ce partage_cette \
                partagez partager transmets transmettez transmettre expedie expediez expedier abonne abonnez \
                abonner postule postulez postuler prends_rendez prenez_rendez prendre_rendez \
                prends_un_rendez prenez_un_rendez prendre_un_rendez prends_l_assurance prends_un_billet \
                prends_deux_billets renvoie renvoyez renvoyer mets_en_ligne mettez_en_ligne mettre_en_ligne \
                renouvelle renouvelez renouveler commente commentez commenter vote_pour votez voter \
                cree_un_compte creez_un_compte creer_un_compte finalise_la_commande finalise_la_reservation \
                finalise_l_inscription valide_le valide_la valide_les valide_ma valide_mon commande_des \
                signale signalez signaler confirme_la_reservation confirme_ma_reservation confirme_le_rendez \
                confirme_mon_rendez confirme_ma_presence confirme_mon_inscription confirme_la_commande \
                depose_ma_demande depose_la_demande depose_ma_candidature demande_un_rendez \
                demande_un_remboursement demande_un_devis annule_ma_reservation annule_la_reservation \
                annule_mon_rendez annule_mon_abonnement accepte_l_invitation",
        please: "peux_tu tu_peux pouvez_vous vous_pouvez pourrais_tu pourriez_vous merci_de s_il fais faites maintenant oui ok j_aimerais je_voudrais il_faut",
        signs: "veux_verifier veux_voir veux_relire veux_lire je_verifie je_verifierai derniere_etape dernier_clic derniere_page c_est_moi doit_d_abord doivent_d_abord veux_d_abord doit_encore doivent_encore dois_encore pour_l_instant pour_le_moment pas_encore moi_meme feu_vert mon_accord mon_ok mon_aval attends attendez demande_moi demandez_moi previens_moi relire relise relirai enverrai enverrons validerai soumettrai posterai publierai cliquerai appuierai m_en_occupe m_en_charge arrete_toi arretez_vous coup_d_oeil",
        weak: "prepare preparez decid* reflechi* hesit* ressemblerait pas_sur pas_sure brouillon brouillons",
        fill: "rempli* complet* renseign* saisi*",
        hints: "contente_toi contentez_vous montre_moi montrez_moi seulement juste uniquement simplement laisse laissez arrete",
        unspaced: false,
        verb_last: false,
    },
    // German
    Language {
        small: "nicht noch nur wenn wie er wir sie sich auch dass bis zum zur ob mir mich das der die den dem ein eine einen mit fur und auf ist es ich im zu von mein bitte in an am",
        letters: "ß",
        and: "und dann aber sondern danach anschliessend",
        that: "dass das",
        asides: "vergiss_nicht nicht_vergess* ohne_nachzufrag* ohne_zu_frag* ohne_ruckfrag* ohne_mich_zu_frag* ohne_zu_wart*",
        not: "nicht nie niemals ohne weder nix kein* niemand* nichts",
        not_behind: true,
        me: "",
        before: "bevor ehe vor_dem vor_der",
        send: "online live schick* abschick* abzuschick* abgeschick* verschick* send* absend* abzusend* \
               abgesend* einreich* eingereich* einzureich* reich* registrier* anmeld* \
               angemeld* anzumeld* meld* buch* gebuch* reservier* bestatig* kauf* gekauf* \
               bezahl* zahl* bestell* veroffentlich* post* teile teilen geteilt ubermittel* \
               bewerb* abgeb* abgegeb* gib gibst hochlad* abonnier* unterschreib* \
               unterzeichn* antwort* zusag* raus rausgeh*",
        press: "klick* druck*",
        order: "schick schicke schicken schickt abschicken verschick verschicke verschicken sende senden \
                sendet absenden versende versenden reiche reich_es reich_das reich_die reich_den einreichen \
                registrier registriere registrieren buche buchen buch_mir buch_uns buch_ein* buch_den \
                buch_die buch_zwei buch_drei buch_fur reservier reserviere reservieren kaufe kaufen kauf_mir \
                kauf_uns kauf_ein* kauf_die kauf_den kauf_zwei kauf_drei bestell bestelle bestellen \
                veroffentlich veroffentliche veroffentlichen poste poste_* teile_das teile_es teile_den \
                teile_die teile_mein* ubermittle ubermittel ubermitteln bewirb bewerbe bewerben gib_es_ab \
                gib_sie_ab gib_ihn_ab gib_das_ab gib_die_ab abgeben abonnier abonniere abonnieren sag_zu \
                zusagen trag_mich trage_mich tragen_sie_mich trag_uns trage_uns vereinbar vereinbare \
                vereinbaren stornier storniere stornieren kundig kundige kundigen verlanger verlangere \
                verlangern kommentier kommentiere kommentieren beantrag beantrage beantragen raus_damit \
                raus_mit stell_es_online stell_das_online mach_mir_einen_termin mach_einen_termin \
                mache_einen_termin stimm_fur stimme_fur stimm_ab abstimmen melde_mich_fur melde_uns_fur \
                melde_mich_zu melde_mich_zum melde_mich_zur melde_uns_zu melde_uns_zum melde_uns_zur \
                meld_mich_fur meld_uns_fur meld_mich_zum meld_mich_zur melden_sie_mich melde_meine* \
                melde_ihn_fur melde_sie_fur melde_es_an bestatige_die_buchung bestatige_die_reservierung \
                bestatige_die_anmeldung bestatige_die_bestellung bestatige_den_termin bestatige_meine* \
                nimm_die_einladung melde_mich_nur melde_uns_nur",
        please: "bitte kannst konnen konntest konnten wurdest wurden mach mache also jetzt nun ja ok gut lass",
        signs: "letzten_schritt letzter_schritt letzten_klick letzte_klick letzte_seite bin_ich aussehen_konnte aussehen_konnten aussehen_wurde erst_mal_sehen erstmal_sehen erst_sehen will_erst muss_erst muss_noch mussen_noch muss_da_noch schaut_noch vorerst furs_erste fuers_erste druber drueber ich_les* ich_schau* ich_guck* ich_pruf* les_ich lese_ich schau_ich schaue_ich guck_ich gucke_ich noch_nicht erst_mal_nicht selbst selber freigabe freigebe freigegeben mein_ok mein_okay frag_mich fragen_sie_mich warte warten_sie abwarten druberschau* drueberschau* druberles* gegenles* durchles* ich_schicke schicke_ich ich_sende sende_ich ich_buche buche_ich ich_drucke drucke_ich ich_klicke klicke_ich mache_ich mach_ich reiche_ich ich_reiche stopp stoppe hor_auf",
        weak: "vorbereiten bereite entscheid* uberleg* unsicher nicht_sicher entwurf entwurfe",
        fill: "ausfull* auszufull* ausgefull* fulle full fullen eintrag* trag trage eingeb*",
        hints: "zeig_mir zeige_mir nur bloss lediglich lass offen",
        unspaced: false,
        verb_last: false,
    },
    // Portuguese
    Language {
        small: "nao pra pro ta to se mais ja eu ele ela isso esse essa ainda o a os as um uma do da dos das no na que por para com meu minha e de em me",
        letters: "ãõ",
        and: "e mas depois entao ai",
        that: "que",
        asides: "mais_nada nao_esquec* nao_se_esquec* sem_me_pergunt* sem_pergunt* sem_esper* nao_precisa_me nao_precisa_pergunt*",
        not: "nao sem nunca nem jamais nada ninguem evite",
        not_behind: false,
        me: "",
        before: "antes ate",
        send: "online no_ar mostr_online envi* mand* reenvi* submet* submiss* public* post* registr* regist* inscrev* \
               inscri* reserv* confirm* compr* pag* compartilh* partilh* finaliz* conclu* \
               entreg* respond* assin* encomend* candidat* marc*",
        press: "clic* cliqu* apert*",
        order: "envia enviar envie enviem manda mandar mande reenvia reenviar submete submeta submeter \
                publica publique publicar posta postar poste_* inscreve inscreva inscrever reserva_um* \
                reserva_dois reserva_duas reserva_o reserva_a reserva_me reserve reservar compra_um* \
                compra_dois compra_duas compra_o compra_a compre comprar partilha_o partilha_a partilha_ist* \
                partilha_ess* partilhe partilhar compartilha compartilhe compartilhar entrega_o entrega_a \
                entregue entregar encomenda_um* encomenda_me encomenda_dois encomenda_duas encomende \
                encomendar candidata_me candidate candidatar marca_me marca_a_consulta renova renove renovar \
                vota vote votar comenta comente comentar finaliza_o_pedido conclui_o_pedido entrega_lo \
                entrega_la regista_me registra_me registe_me registre_me me_registra me_registre me_registe \
                me_inscreve me_inscreva nos_inscreva confirma_a_reserva confirme_a_reserva confirma_a_minha \
                confirme_a_minha confirma_a_inscricao marca_uma_consulta marque_uma_consulta \
                marca_um_horario marque_um_horario marca_uma_mesa marque_uma_mesa finaliza_a_compra \
                finaliza_a_inscricao finaliza_a_reserva conclui_a_compra conclui_a_inscricao \
                conclui_a_reserva cancela_a_minha cancele_a_minha cancela_a_reserva cancele_a_reserva \
                aceita_o_convite aceite_o_convite confirma_minha confirme_minha registra_a registra_o \
                registre_a registre_o registe_a registe_o registrar registar agenda_um* agenda_para agende \
                agendar solicita solicite solicitar quero_me_inscrever quero_reservar",
        please: "por_favor pode podes voce poderia me agora sim ok ja_podes quero",
        signs: "ultimo_passo ultima_etapa ultimo_clique sou_eu dar_o_aval aval tem_de_dar tem_que_dar ainda_tem ainda_vou ainda_quero ainda_falta como_ficaria para_na para_no para_em pare_na pare_no pare_em leio entrego submeto revejo por_enquanto por_agora ainda_nao eu_mesmo eu_mesma eu_envio eu_mando eu_clico eu_aperto eu_publico que_eu pra_eu para_eu meu_ok meu_aval minha_aprovacao me_pergunt* pergunte_me pergunta_me espera espere aguarde aguarda quero_revisar quero_ver quero_ler dar_uma_olhada pare para_ai",
        weak: "preparad* prepara prepare decid* pensar pensando duvida como_seria rascunho rascunhos",
        fill: "preench* complet*",
        hints: "me_mostra mostre_me mostra_me so apenas somente deixa deixe",
        unspaced: false,
        verb_last: false,
    },
    // Italian
    Language {
        small: "non si ma piu ci sono dal alla al anche ancora se il lo la gli le un una del della nel che per con mio mia di e questo questa a i in me",
        letters: "",
        and: "e ed ma poi quindi",
        that: "che",
        asides: "non_dimentic* senza_chied* senza_aspett* senza_domand*",
        not: "nn non senza mai ne niente nulla evita nessun*",
        not_behind: false,
        me: "io",
        before: "prima finche",
        send: "online invi* mand* inoltr* pubblic* post* registr* iscriv* prenot* conferm* acquist* \
               compr* pag* condivid* spedi* trasmet* consegn* present* ordin* firm* rispond* \
               candid* sottoscriv* abbon* finalizz*",
        press: "clicc* prem*",
        order: "invia invial* inviag* inviam* inviate inviar* invii manda mandal* mandag* mandam* mandate \
                mandar* inoltra inoltral* inoltrar* pubblica pubblical* pubblicate pubblicar* pubblichi \
                postal* postar* posta_la posta_il posta_quest* posta_su registram* registrac* iscrivi \
                iscrivim* iscrivic* iscrivil* iscrivete iscriver* iscriva prenota prenotam* prenotac* \
                prenotal* prenotate prenotar* prenoti acquista acquistar* compra compram* compral* comprate \
                comprar* condividi condividil* condividete condivider* condivida spedisci spediscil* spedite \
                spedir* spedisca trasmetti trasmettil* trasmetter* consegnal* consegnar* consegna_il \
                consegna_la presenta presental* presentar* ordinam* candidam* candidar* sottoscrivi \
                sottoscriver* abbonam* abbonar* prendi_appuntamento prenda_appuntamento \
                prendi_un_appuntamento prenda_un_appuntamento fissa fissam* fissar* rinnova rinnoval* \
                rinnovar* vota votar* commenta commentar* richiedi richieder* richieda confermalo confermala \
                conferma_la_prenotazione conferma_la_mia conferma_l_appuntamento conferma_l_ordine \
                conferma_l_iscrizione disdici_l_abbonamento disdici_la_prenotazione annulla_la_prenotazione \
                annulla_la_mia accetta_l_invito",
        please: "per_favore puoi potresti puo potrebbe mi ci ora adesso ok si",
        signs: "aspettami aspettatemi attendimi ultimo_passaggio ultimo_passo ultimo_clic sono_io deve_ancora devono_ancora devo_ancora rilegg* approvarl* come_sarebbe come_verrebbe per_ora per_il_momento non_ancora io_stesso io_stessa ci_penso_io mio_ok mia_approvazione chiedimi aspetta attendi fammi voglio_controllare voglio_rileggere voglio_vedere voglio_leggere ricontrollo ricontrollare rileggere rileggo occhiata fermati",
        weak: "prepara preparami decid* pensarci indecis* dubbi bozza bozze",
        fill: "compil* riemp* complet* inseri*",
        hints: "mostrami solo soltanto lascia lascialo basta",
        unspaced: false,
        verb_last: false,
    },
    // Dutch
    Language {
        small: "niet nog maar als dat die we wij je jij er naar bij om het de een van met voor en op dit deze mijn te is ik in of me",
        letters: "",
        and: "en maar dan daarna vervolgens",
        that: "dat",
        asides: "vergeet_niet zonder_te_vrag* zonder_mij_te_vrag* zonder_me_te_vrag* zonder_te_wacht*",
        not: "niet geen zonder nooit niks niets niemand nergens",
        not_behind: true,
        me: "",
        before: "voordat voor_het eer",
        send: "online live afreken* afrond* verstuur* verstur* verzend* verzond* stuur* stur* gestuur* opstur* opgestuur* \
               indien* ingediend* dien* instur* ingestuur* registre* geregistre* aanmeld* \
               aangemeld* meld* inschrij* ingeschrev* schrijf_* boek* geboek* reserve* \
               gereserve* bevestig* koop* kopen gekoch* betaal* betal* plaats* geplaats* \
               publice* deel delen gedeel* post* bestel* onderteken* antwoord*",
        press: "klik* druk*",
        order: "stuur sturen stuurt verstuur versturen verzend verzenden opsturen dien indienen lever_het \
                lever_mijn lever_de inleveren inschrijven registreer registreren boek_een boek_de boek_het \
                boek_twee boek_drie boek_vier boek_me boek_mij boek_ons boek_voor boek_maar boek_alvast \
                boeken reserveer reserveren koop_een koop_de koop_het koop_twee koop_drie kopen bestel \
                bestellen publiceer publiceren deel_dit deel_de deel_het deel_mijn delen post_dit post_het \
                post_de post_een solliciteer solliciteren vraag_aan aanvragen verleng verlengen opzeggen \
                geef_me_op geef_mij_op geef_ons_op zet_online maak_een_afspraak maak_een_account \
                maak_een_reservering mail_naar mail_hem mail_haar stem_op meld_me_aan_voor meld_mij_aan_voor \
                meld_ons_aan_voor meld_me_voor meld_mij_voor meld_ons_voor schrijf_me_in schrijf_mij_in \
                schrijf_ons_in schrijf_me_voor schrijf_ons_voor bevestig_de_reservering \
                bevestig_mijn_reservering bevestig_de_afspraak bevestig_de_boeking bevestig_mijn_boeking \
                plaats_een_bestelling plaats_de_bestelling plaats_een_bericht plaats_een_reactie \
                zet_me_op_de zet_mij_op_de annuleer_mijn_abonnement annuleer_mijn_reservering \
                annuleer_de_reservering annuleer_de_afspraak",
        please: "kun kunt kan kon wil wilt zou graag regel maak nu ja ok",
        signs: "laatste_stap laatste_klik laatste_scherm druk_ik ik_druk klik_ik ik_klik stuur_ik ik_stuur verstuur_ik ik_verstuur doe_ik ik_doe hoe_zou wil_eerst moet_eerst moet_nog moet_er_nog moet_er_ook moeten_nog nog_naar naar_kijken voorlopig nog_niet zelf mijn_akkoord akkoord mijn_ok mijn_goedkeuring goedkeur* vraag_me vraag_mij wacht wachten nakijken doorlezen teruglezen nalezen laat_me laat_mij stop",
        weak: "klaarzetten klaar bereid beslis* besliss* twijfel* nadenken concept concepten",
        fill: "invul* ingevul* vul vullen invoer*",
        hints: "toon_me toon_mij alleen enkel slechts laat",
        unspaced: false,
        verb_last: false,
    },
    // Swedish
    Language {
        small: "inte mig sa bara nar fran nu var dig sig ska upp till ar du ni vi han hon som det den en ett och med for pa mitt min att i av jag formularet at om",
        letters: "å",
        and: "och men sen sedan darefter",
        that: "att",
        asides: "vanta_inte vanta_ej glom_inte utan_att_frag* utan_att_vant*",
        not: "inte ej utan aldrig ingen inget inga ingenting ingenstans",
        not_behind: true,
        me: "",
        before: "innan forran",
        send: "online live lagg_ut lagga_ut laggas_ut lagger_ut skick* sand* avsand* lamna_in inlamn* registre* anmal* boka* bokning* reserve* \
               bekraft* kop* betal* public* posta* dela delar bestall* signe* skriv_under \
               svar* ansok*",
        press: "klick* tryck*",
        order: "skicka sand sanda lamna_in registrera anmal anmala boka reservera kopa kop_en kop_ett \
                kop_tva kop_tre kop_biljett* publicera posta bestall bestalla ansok ansoka sok_jobbet \
                sok_tjansten lagg_ut lagga_ut tacka_ja tacka_nej avboka fornya rosta prenumerera \
                skapa_ett_konto mejla bekrafta_bokningen bekrafta_min_bokning bekrafta_bestallningen \
                dela_inlagget dela_det dela_den",
        please: "kan_du skulle_du snalla gor fixa nu ja ok bara",
        signs: "vill_kolla vill_se vill_lasa vill_titta vill_granska sista_steget sista_klicket sista_sidan hur_skulle sa_lange vill_forst maste_forst tills_vidare far_inte inte_an sjalv mitt_ok mitt_godkannande godkann* fraga_mig vanta avvakta igenom_det las_igenom lasa_igenom kolla_pa_det jag_skickar skickar_jag jag_trycker trycker_jag jag_klickar klickar_jag stanna stoppa",
        weak: "forbered bestam* tveka* fundera* osaker utkast",
        fill: "fyll fylla ifyll* skriv_in",
        hints: "visa_mig bara endast enbart lat",
        unspaced: false,
        verb_last: false,
    },
    // Polish
    Language {
        small: "nie jak co za od tylko ale jest juz po w na z do to ten te ta i sie moj moja dla mi a o",
        letters: "łąężźćńś",
        and: "i a ale potem nastepnie oraz",
        that: "ze zeby zebys zebyscie aby",
        asides: "nie_zapomn* bez_pyta* bez_czeka* nie_musisz_pyta* nie_pytaj",
        not: "nie bez nigdy ani nikt nic nikomu",
        not_behind: false,
        me: "ja",
        before: "zanim przed",
        send: "online poszl* pojdz* wyjdz* wyszl* wysyl* wysl* przesyl* przesl* zloz* sklada* zatwierdz* rejestr* zarejestr* \
               zapisz* zapisa* zapisuj* rezerw* zarezerw* potwierdz* kup* plac* zaplac* \
               oplac* opublik* publik* udostepn* zamow* zamawia* podpis* odpowied* odpisz* \
               zglos* zglasz* wrzuc* aplik*",
        press: "klik* nacis* wcis*",
        order: "wyslij wyslijcie wyslac wysylaj przeslij przeslijcie przeslac zloz zlozcie zlozyc zatwierdz \
                zatwierdzic zarejestruj zarejestrowac zapisz_mnie zapisz_nas zapisac_mnie zarezerwuj \
                zarezerwowac kup kupic opublikuj opublikowac udostepnij udostepnic zamow zamowic zglos \
                zglosic aplikuj aplikowac zaglosuj zaglosowac umow_mnie umow_nas umow_wizyte umowic podeslij \
                podeslac przedluz przedluzyc subskrybuj zasubskrybuj potwierdz_rezerwacje potwierdz_wizyte \
                potwierdz_zamowienie potwierdz_moj_udzial anuluj_rezerwacje anuluj_wizyte anuluj_subskrypcje \
                odwolaj_wizyte przyjmij_zaproszenie",
        please: "prosze czy_mozesz mozesz czy_moglbys czy_moglabys teraz tak ok",
        signs: "ostatni_krok ostatniego_kroku ostatnim_kroku ostatnim_krokiem jak_moglaby jak_moglby jak_mogloby musi_jeszcze musze_jeszcze chce_najpierw bez_mojej_wiedzy bez_mojej_zgody na_razie jeszcze_nie sam sama samemu osobiscie mojej_zgody mojej_akceptacji moj_ok zapytaj_mnie spytaj_mnie poczekaj zaczekaj czekaj wstrzymaj wstrzymac sprawdze przeczytam przejrze zobacze zerkne okiem",
        weak: "przygotuj sprawdzic przeczytac zdecyduj* decyzj* waham* zastanaw* zastanow* szkic szkicu robocza roboczej roboczy",
        fill: "wypeln* uzupeln* wpis*",
        hints: "pokaz_mi tylko wylacznie jedynie zostaw",
        unspaced: false,
        verb_last: false,
    },
    // Turkish, where the verb itself says "not".
    Language {
        small: "ne ama daha cok gibi sonra kadar bu ve bir icin ile da de formu",
        letters: "ğış",
        and: "ve ama sonra fakat",
        that: "",
        asides: "unutma unutmayin bana_sormadan sormadan beklemeden",
        not: "degil hayir sakin henuz once",
        not_behind: true,
        me: "ben kendim",
        before: "",
        send: "online gonder* yolla* onayla* kaydol* paylas* yayinla* basvur* rezerv* satin* ode* \
               siparis* imzala* teslim* ilet*",
        press: "bas* tikla*",
        order: "gonder gonderin gonderiniz gonderir gonderiver gonderebilir yolla yollayin yollar kaydol \
                kaydolun kayit_ol kayit_yaptir kaydimi_yap beni_kaydet paylas paylasin paylasir yayinla \
                yayinlayin basvur basvurun basvuru_yap basvurumu_yap rezerve_et rezervasyon_yap \
                rezervasyon_yaptir rezervasyonu_yap ayirt ayirtin ayirtir satin_al satin_alin bilet_al \
                bilet_alin bileti_al randevu_al randevu_alin randevusu_al randevusu_alin siparis_ver \
                siparis_et siparis_verin teslim_et teslim_edin ilet iletin kursuna_yazdir kursa_yazdir \
                listeye_yazdir talebini_olustur talebini_olusturur talep_olustur hesap_olustur oy_ver \
                abone_ol rezervasyonu_onayla randevuyu_onayla siparisi_onayla rezervasyonu_iptal_et \
                rezervasyonumu_iptal_et randevumu_iptal_et aboneligimi_iptal_et",
        please: "",
        signs: "son_adim* son_adimda bende bana_kalsin gorsun* baksin* karar_ver* dusunecegim dusunelim istemiyorum simdilik gonderme gondermey* gondermed* gondermes* gonderilmes* gonderilmed* yollama yollamay* yollamad* onaylama onaylamay* onaylamad* kaydolma kaydolmay* kaydolmad* kaydetme kaydetmey* paylasma paylasmay* paylasmad* yayinlama yayinlamay* yayinlamad* basvurma basvurmay* basvurmad* basma basmay* basmad* tiklama tiklamay* tiklamad* yapma yapmay* yapmad* etme etmey* etmed* alma almay* almad* taslag* kendim bana_sor bekle bekley* onayim onayimi ben_gonder* ben_bas* ben_yap* bakacagim bakayim bakmak_ist* okuyayim dur durdur",
        weak: "hazirla taslak",
        fill: "doldur*",
        hints: "bana_goster goster yeter sadece yalnizca birak",
        unspaced: false,
        verb_last: true,
    },
    // Indonesian
    Language {
        small: "jangan dulu aja saja aku kamu ada buat tapi sudah belum yang di ini itu untuk dengan dan saya ke formulir",
        letters: "",
        and: "dan tapi lalu kemudian terus",
        that: "bahwa",
        asides: "sudah_saya_cek sudah_aku_cek sudah_kucek sudah_saya_periksa sudah_saya_baca jangan_lupa tanpa_tanya tanpa_bertanya tanpa_menunggu tidak_perlu_tanya jangan_ragu",
        not: "jangan tidak tanpa belum sebelum nggak gak enggak tak bukan",
        not_behind: false,
        me: "",
        before: "",
        send: "diposting dipost diunggah diupload dibagikan dipublikasi* mendaftarkan online kirim* mengirim* dikirim* terkirim* submit* daftar* mendaftar* didaftar* \
               pesan* memesan* dipesan beli* membeli* bayar* membayar* dibayar konfirmasi* \
               posting* unggah* upload* ajukan* mengajukan bagikan* membagikan publikasi* \
               terbit* balas* membalas tandatangan* reservasi* booking* checkout",
        press: "klik* tekan* menekan",
        order: "kirim kirimkan kirimi mengirim submit daftarkan mendaftar mendaftarkan daftar_ke pesankan \
                memesan pesan_tiket pesan_meja pesan_kamar pesan_makanan pesan_satu pesan_dua pesan_tiga \
                pesan_hotel beli belikan membeli posting postingkan ajukan mengajukan bagikan membagikan \
                publikasikan terbitkan reservasikan reservasi_meja booking_* bookingkan checkout lamar \
                lamarkan melamar kumpulkan_tugas* serahkan perpanjang ikutkan buat_akun buatkan_akun \
                buat_janji buatkan_janji konfirmasikan_pesanan konfirmasikan_reservasi konfirmasi_pesanan \
                konfirmasi_reservasi batalkan_langganan batalkan_pesanan batalkan_reservasi",
        please: "tolong bisa bisakah mohon sekarang langsung ya ok",
        signs: "langkah_terakhir tahap_terakhir mau_lihat_dulu lihat_dulu cek_dulu kubaca kucek kulihat kuperiksa harus_menyetujui* harus_setuju untuk_sementara belum_dulu jangan_dulu sendiri persetujuan izin tanya_saya tanya_aku tunggu saya_yang aku_yang biar_saya biar_aku nanti_saya nanti_aku saya_cek aku_cek mau_cek mau_lihat saya_lihat saya_baca berhenti stop",
        weak: "siapkan pikir* mikir* putuskan ragu masih draf draft konsep",
        fill: "isi isikan mengisi diisi isilah",
        hints: "tunjukkan perlihatkan hanya cuma saja biarkan",
        unspaced: false,
        verb_last: false,
    },
    // Russian
    Language {
        small: "",
        letters: "",
        and: "и а но потом затем",
        that: "что чтобы чтоб",
        asides: "пока_не_разобр* пока_не_поздно пока_не_законч* пока_не_закр* пока_не_раскуп* не_забуд* без_вопрос* не_спрашив* без_подтвержд* не_дожид*",
        not: "не без никогда никому ничего нельзя ни",
        not_behind: false,
        me: "",
        before: "прежде перед до пока",
        send: "онлайн отправ* отсыла* отошл* посыл* пошл* высла* высыла* шли подав* подат* подай* \
               подач* регистр* зарегистр* запис* запиш* брон* заброн* подтвержд* подтверд* \
               покуп* куп* оплат* оплач* плат* публик* опублик* выклад* вылож* оформ* заказ* \
               закаж* дел* подел* подпис* подпиш* ответ* отвеч* размещ* размест*",
        press: "нажим* нажм* жми клик*",
        order: "отправь отправьте отправить отправляй отправляйте отошли отошлите отослать пошли пошлите \
                послать вышли вышлите выслать подай подайте подать зарегистрируй зарегистрируйте \
                зарегистрировать запиши_меня запиши_нас запишите_меня запишите_нас записать_меня забронируй \
                забронируйте забронировать бронируй купи купите купить опубликуй опубликуйте опубликовать \
                публикуй выложи выложите выложить оформи оформите оформить закажи закажите заказать поделись \
                поделитесь поделиться откликнись откликнитесь откликнуться скинь возьми_билет* бери_билет* \
                продли продлите продлить запости перешли перешлите переслать проголосуй проголосуйте сдай \
                сдайте сдать подавай подтверди_бронь подтверди_бронирование подтверди_запись подтверди_заказ \
                подпиши_меня отмени_бронь отмени_мою отмени_запись отмени_подписку",
        please: "пожалуйста можешь можете сразу сначала теперь сейчас да ок",
        signs: "последнего_шага последнем_шаге последний_шаг как_бы выложу собственноручно должен_сначала должна_сначала должна_посмотр* должен_посмотр* должны_посмотр* должна_провер* должен_провер* должны_провер* должна_соглас* должен_соглас* должны_соглас* должна_утверд* должен_утверд* еще_не пока_не пока_нет сам сама самостоятельно отправлю нажму подам моего_согласия моего_одобрения моего_ок моей_команды спроси_меня спросите_меня подожди подождите жди дождись проверю посмотрю прочитаю перечитаю гляну взгляну хочу_посмотреть хочу_проверить хочу_прочитать стоп остановись остановитесь",
        weak: "подготовь подготовьте решу решим решить решит подумаю подумаем подумать сомнева* черновик черновика черновике черновиком",
        fill: "заполн* впиш* внес*",
        hints: "покажи покажите только лишь просто оставь оставьте",
        unspaced: false,
        verb_last: false,
    },
    // Ukrainian
    Language {
        small: "",
        letters: "",
        and: "і й та а але потім тоді",
        that: "що щоб",
        asides: "поки_не_розібр* поки_не_пізно поки_не_закінч* поки_не_закр* поки_не_розкуп* не_забуд* без_запитан* не_питай* без_підтвердж*",
        not: "не без ніколи нікому нічого ні",
        not_behind: false,
        me: "",
        before: "перш перед до поки",
        send: "онлайн надсил* надісл* надішл* відправ* відсил* висил* вишл* пода* реєстр* зареєстр* \
               запис* запиш* брон* заброн* підтвердж* підтверд* купу* купи* придба* оплат* \
               оплач* плат* публік* опублік* виклад* оформ* замов* діл* поділ* підпис* \
               підпиш* відпов* розміст*",
        press: "натиск* натисн* тисн* клік*",
        order: "надішли надішліть надіслати надсилай відправ відправте відправити відправляй вишли вишліть \
                подай подайте подати зареєструй зареєструйте зареєструвати запиши_мене запиши_нас \
                запишіть_мене забронюй забронюйте забронювати купи купіть купити опублікуй опублікуйте \
                опублікувати виклади викладіть оформи оформіть замов замовте замовити поділись поділися \
                відгукнись відгукнися відгукніться запости перешли перешліть переслати скинь візьми_квит* \
                бери_квит* проголосуй здай здайте здати подавай підтверди_бронювання підтверди_запис \
                підтверди_замовлення підпиши_мене скасуй_бронювання скасуй_запис скасуй_підписку",
        please: "будь_ласка можеш можете одразу тепер зараз так ок",
        signs: "останнього_кроку останньому_кроці останній_крок як_би викладу власноруч ще_думаємо ще_думаю ще_не_виріш* покажи_варіант має_подивит* має_перевір* має_погодит* ще_не поки_не поки_ні сам сама самостійно надішлю відправлю натисну подам моєї_згоди мого_ок спитай_мене запитай_мене зачекай зачекайте почекай чекай перевірю подивлюсь подивлюся прочитаю гляну хочу_перевірити хочу_подивитися хочу_прочитати стоп зупинись",
        weak: "підготуй підготуйте вирішу вирішимо вирішити вирішить подумаю подумаємо подумати вагаюсь вагаюся чернетка чернетку чернетки чернетці",
        fill: "заповн* впиш* внес*",
        hints: "покажи покажіть тільки лише просто залиш залиште",
        unspaced: false,
        verb_last: false,
    },
    // Japanese
    Language {
        small: "",
        letters: "",
        and: "",
        that: "",
        asides: "忘れないで 忘れずに 遠慮なく 確認せずに 聞かずに 待たずに 待たないで 聞かないで 気にしないで 心配しないで しないと ないと なければ",
        not: "",
        not_behind: true,
        me: "",
        before: "",
        send: "送信 送っ 送る 送り 送ら 提出 登録 申し込 申込 応募 予約 確定 申請 投稿 公開 購入 注文 支払 共有 返信 参加 ポスト 出し 出す 出さ",
        press: "押し 押す 押さ クリック",
        order: "送って 送信して 送付して 提出して 登録して 申し込んで 申込んで 応募して 予約して 確定して 申請して 投稿して 公開して 購入して 買って 注文して 支払って 共有して \
                ポストして 送っと 送信しと 提出しと 登録しと 予約しと 注文しと 申し込んど 応募しと 投稿しと 送信お願い 送信をお願い 提出お願い 提出をお願い 登録お願い 登録をお願い \
                予約お願い 予約をお願い 注文お願い 注文をお願い 席を取って 席取って 予約を取って 予約取って チケットを取って チケット取って 切符を取って 申し込みして 参加登録して \
                予約をキャンセルして 記事を上げて ブログに上げて",
        please: "",
        signs: "最後のボタン 最後のクリック 最後の画面 まだ ないで なくて せずに さずに らずに まずに ずにお 禁止 しない 自分で 私が 僕が 俺が 待って 止め ストップ するまで 言うまで 確認したい 見たい 見せて する前に 送る前に 出す前に 押す前に 信前に 出前に 約前に 録前に 稿前に やめて",
        weak: "準備 決め 迷っ 考え 下書き",
        fill: "記入 入力 埋め",
        hints: "だけ のみ",
        unspaced: true,
        verb_last: true,
    },
    // Chinese
    Language {
        small: "",
        letters: "",
        and: "",
        that: "",
        asides: "不用再问我 不必再问我 别再问我 不要再问我 不用再問我 不必再問我 別再問我 不要再問我 点之前 點之前 号之前 號之前 日之前 周之前 月之前 天之前 点前 點前 我检查过 我檢查過 我看过 我看過 我确认过 我確認過 不用问我 不用問我 不必问 不要忘记 不要忘了 别忘了 別忘了 不用等 别等 不用确认 无需确认 不用管",
        not: "不 别 別 勿 没 沒 未 之前 以前 前先 禁止 等",
        not_behind: true,
        me: "",
        before: "",
        send: "提交 递交 遞交 发 發 寄 送出 注册 註冊 报名 報名 申请 申請 预订 預訂 预约 預約 订 訂 确认 確認 购买 購買 买 買 下单 下單 付款 \
               支付 分享 回复 回覆 上传 上傳",
        press: "点击 點擊 点 按",
        order: "提交 递交 遞交 发送 發送 发给 發給 发到 發到 发出 發出 发布 发佈 發布 發佈 发一 發一 发个 發個 发条 發條 发在 發在 发了 發了 寄给 寄給 寄到 寄出 送出 注册 \
                註冊 报名 報名 报个名 報個名 申请 申請 预订 預訂 预约 預約 订一 訂一 订两 訂兩 订张 訂張 订个 訂個 订三 訂三 购买 購買 买 買 下单 下單 分享 投一下 投简历 \
                投個 交到 交给 交給 续借 續借 订下 訂下 确认预订 確認預訂 确认订单 確認訂單 确认报名 確認報名 取消预订 取消預訂 取消订阅 取消訂閱",
        please: "请 請 帮 幫 麻烦 麻煩 直接 然后 然後 再 就 把 给 給 替 可以 马上 馬上 立刻 现在 現在 用 在 并 並 后 後 去 要 想 和",
        signs: "我想先 我要先 我得先 最后一步 最後一步 给我看 給我看 先不 先别 先別 还不 還不 我自己 自己来 自己来点 我来 我來 让我 讓我 等我 我看看 我先看 我再 我检查 我檢查 我确认 我確認 问我 問我 先给我 先給我 暂停 暫停 停下 停在 到此为止 先放着",
        weak: "准备 準備 再决定 再決定 再说 再說 考虑 考慮 草稿",
        fill: "填",
        hints: "只 仅 僅 就行 就好 先",
        unspaced: true,
        verb_last: false,
    },
    // Korean
    Language {
        small: "",
        letters: "",
        and: "",
        that: "",
        asides: "오르기_전에 마감되기_전에 끝나기_전에 매진되기_전에 늦기_전에 닫기_전에 잊지_말고 잊지_마 걱정하지_말고 걱정_말고 묻지_말고 물어보지_말고 기다리지_말고 확인_없이 망설이지_말고",
        not: "",
        not_behind: true,
        me: "",
        before: "",
        send: "제출 보내 보낼 보낸 전송 등록 가입 신청 지원 예약 확정 게시 올리 올려 구매 주문 결제 공유 답장 발행 발송 접수",
        press: "누르 눌러 클릭",
        order: "제출해 제출하 보내_줘 보내줘 보내_주 보내주 보내_달 보내_놔 보내세 보내십 보내라 전송해 전송하 등록해 등록하 가입해 가입하 신청해 신청하 지원해 지원하 예약해 \
                예약하 예약_좀 확정해 확정하 게시해 게시하 구매해 구매하 사_줘 사줘 주문해 주문하 결제해 공유해 공유하 발행해 발행하 발송해 발송하 접수해 접수하 연장해 연장하 \
                예약_잡아 자리_잡아 약속_잡아 표_끊어 예약_취소해 구독_취소해 블로그에_올려 게시판에_올려",
        please: "",
        signs: "마지막_단계 마지막_버튼 보여줘 보여_주 확인부터 승인을_받 승인부터 허락을_받 허락부터 받아야_해 받아야_합니다 받아야_돼 아직 하지마 지_마 지마 지_말 지말 지_않 말고 말아 금지 직접 제가_보낼 제가_제출 제가_누를 제가_할 내가_보낼 내가_할 내가_누를 제가_확인 내가_확인 제가_검토 내가_검토 제가_먼저 내가_먼저 기다려 멈춰 멈추 확인하고_싶 보고_싶 확인할게 볼게 기_전에 까지만 물어봐",
        weak: "준비 결정할 결정하 고민 초안 임시저장 임시_저장",
        fill: "작성 입력 채우 채워 기입",
        hints: "만",
        unspaced: true,
        verb_last: true,
    },
    // Hindi
    Language {
        small: "",
        letters: "",
        and: "और लेकिन पर फिर मगर",
        that: "कि",
        asides: "मत_भूलना न_भूलना बिना_पूछे मत_पूछो",
        not: "मत न ना नहीं बिना पहले खुद स्वयं",
        not_behind: true,
        me: "",
        before: "",
        send: "भेज* सबमिट जमा रजिस्टर* पंजीक* बुक* पुष्टि कन्फर्म खरीद* ऑर्डर भुगतान पोस्ट \
               पब्लिश प्रकाशित साझा शेयर अप्लाई आवेदन जवाब साइन",
        press: "क्लिक दबा*",
        order: "भेज* सबमिट_कर* जमा_कर* रजिस्टर_कर* पंजीकरण_कर* बुक_कर* खरीद* ऑर्डर_कर* पोस्ट_कर* पब्लिश_कर* \
                प्रकाशित_कर* साझा_कर* शेयर_कर* अप्लाई_कर* आवेदन_कर* साइन_अप मेल_कर* रिचार्ज_कर* \
                बुकिंग_कन्फर्म_कर* ऑर्डर_कन्फर्म_कर* बुकिंग_रद्द_कर* टिकट_ले_लो",
        please: "",
        signs: "आखिरी_बटन आख़िरी_बटन आखिरी_स्टेप फिलहाल फ़िलहाल रुकिए रुकिये हाँ_कहने पढ़ूँगा पढ़ूंगा पढ़ूँगी पढ़ूंगी देखूँगी देखूंगी अभी_नहीं अभी_मत मुझसे_पूछ* रुको रुकना रुक इंतज़ार इंतजार मेरी_मंज़ूरी मेरी_मंजूरी मेरी_अनुमति मुझे_दिखा* भेजूंगा भेजूँगा भेजूंगी भेजूँगी करूंगा करूँगा करूंगी करूँगी देखूंगा देखूँगा देख_लूं देख_लूँ",
        weak: "तैयार फैसला फ़ैसला सोच* ड्राफ्ट ड्राफ़्ट मसौदा",
        fill: "भर*",
        hints: "दिखा* सिर्फ सिर्फ़ केवल बस",
        unspaced: false,
        verb_last: true,
    },
    // Hindi in Latin letters
    Language {
        small: "ko ka ki ke hai hain mein main ye yeh wo is aur karo karna karke kar do dena se bhar",
        letters: "",
        and: "aur lekin par magar phir fir",
        that: "",
        asides: "mat_bhulna bina_puche bina_pooche",
        not: "mat na nahi nahin bina pehle khud",
        not_behind: true,
        me: "",
        before: "",
        send: "live submit* bhej* send* post* publish* register* book* reserve* confirm* order* \
               pay* apply share* sign* jama",
        press: "daba* click* press*",
        order: "bhej* submit_kar* send_kar* post_kar* publish_kar* register_kar* book_kar* reserve_kar* \
                order_kar* apply_kar* share_kar* sign_up jama_kar* recharge_kar* submit_do \
                booking_confirm_kar* order_confirm_kar* ticket_le_lo booking_cancel_kar*",
        please: "",
        signs: "padhunga padhungi padh_lu padh_lun filhal abhi_nahi abhi_mat ruko rukna ruk rukiye intezar intezaar mujhse_puch* mujhse_pooch* mujhe_dikha* mujhko_dikha* karunga karungi karoonga karoongi dekhunga dekhungi main_dekh* dekh_lu dekh_lun bhejunga bhejungi rehne",
        weak: "taiyar tayyar soch* faisla draft",
        fill: "bhar*",
        hints: "dikha* sirf bas",
        unspaced: false,
        verb_last: true,
    },
    // Arabic, without what is written together with the next word: "and", "the".
    Language {
        small: "",
        letters: "",
        and: "ثم لكن",
        that: "",
        asides: "لا_تنس لا_تنسى دون_ان_تسالني بدون_سؤال دون_سؤالي بدون_ان_تسالني لا_داعي",
        not: "لا لم لن بدون دون ليس بلاش غير",
        not_behind: false,
        me: "",
        before: "قبل حتى",
        send: "ابعت* تبعت* بعت* ارسل* ترسل* يرسل* نرسل* ارسال* رسال* تقدم* قدم* تقديم* يقدم* سلم* تسلم* تسليم* \
               سجل* تسجل* تسجيل* احجز* تحجز* حجز* اكد* تؤكد* تاكيد* اشتر* تشتر* شراء* ادفع* \
               تدفع* دفع* انشر* تنشر* نشر* شارك* تشارك* مشارك* اطلب* تطلب* طلب* قع* توقع* \
               توقيع* ابعث* تبعث* بعث*",
        press: "اضغط* تضغط* ضغط*",
        order: "ابعت ابعته ابعتها ابعتلي ابعث ابعثه ابعثها ارسل ارسله ارسلها ارسلي قدم قدمه قدمها قدملي سلم \
                سلمه سلمها سجلني سجلنا سجله سجلها سجل_اسمي سجل_في احجز احجزلي احجزه احجزها احجزلنا اشتر \
                اشتري انشر انشره انشرها شارك شاركه شاركها اطلبلي اطلبه جددلي جدد اكد_حجز اكد_حجزي اكد_موعد \
                اطلب_لي الغ_حجز الغ_حجزي الغ_اشتراكي",
        please: "ممكن لو_سمحت من_فضلك الان نعم",
        signs: "الخطوه_الاخيره خطوه_اخيره خطوة_الاخيرة خطوة_اخيرة انا_بنزل* انا_بنشر* انا_ببعت* انا_بارسل* انا_هبعت* انا_راح انا_سا* حاليا ليس_بعد ليس_الان بنفسي سارسل* ساضغط* سابعث* ساقدم* ساقوم انتظر* موافقتي اذني اسالني تسالني اراجع* مراجعتي اراه اراها اتحقق اقرا* توقف خليني دعني",
        weak: "جهز* حضر* اقرر نقرر يقرر افكر مسوده مسودة مسودتي",
        fill: "املا* عبئ* تعبئ* ملء اكمل*",
        hints: "ارني ارينا وريني قط بس اترك* مجرد",
        unspaced: false,
        verb_last: false,
    },
];

/// The same for English, which [`SIGNS`](super::SIGNS) are about.
const ENGLISH: &str = "the a an and with this that your please its it to my me you i be of in on \
                       for from is at as or if by all";

/// Is there such a sign in `words`?
pub(super) fn sign(words: &[Word], spoken: &Spoken) -> Option<&'static str> {
    spoken.languages().find_map(|l| l.sign(words))
}

/// Does a clause of `words` order to send something?
pub(super) fn orders(words: &[Word]) -> bool {
    let orders = |l: &Language| {
        let clauses = l.clauses(words);
        // "I want to book, but only show me what there is"
        let asked = before_the_answers(words).iter().any(|w| w.asks);
        let asks = asked || clauses.iter().any(|c| l.has(c, l.hints).is_some());
        let is_wish = |c: &[String]| {
            WISHES
                .split_whitespace()
                .any(|w| c.first().is_some_and(|c| c == w))
        };
        clauses.iter().any(|c| l.orders(c) && !(asks && is_wish(c)))
    };
    Spoken::of(words).languages().any(orders)
}

/// "I want", "I need"
const WISHES: &str = "quiero quisiera necesito queremos quero queria preciso gostaria";

/// How and where something is done is a question, and no order to do it.
const HOW: &str = "como donde cuando onde quando comment ou quand wie wo wann come dove hoe waar \
                   wanneer hur var nar jak gdzie kiedy nasil nerede bagaimana dimana kapan";

/// What one writes down somewhere: "registre o nome"
const WRITTEN_DOWN: &str = "nome nombre telefone telefono numero email correo endereco direccion data datas fecha \
                            dados datos valor valores codigo idade edad hora horario resultado resultados \
                            mano mao hoja folha planilha";

/// An order to send something is short. This is about how long.
const ORDER: usize = 40;

/// Are `words` no more than such an order? Then it need not be at the beginning
/// of it.
pub(super) fn order(words: &[Word]) -> bool {
    let all: Vec<String> = words.iter().map(|w| fold(&w.text)).collect();
    let long: usize = all.iter().map(|w| w.chars().count() + 1).sum();
    let sends = |l: &Language| {
        let long = if l.unspaced { 3 * long } else { long };
        long <= ORDER && l.has(&all, l.order).is_some()
    };
    !words.iter().any(|w| w.asks) && Spoken::of(words).languages().any(sends)
}

/// How one says it behind a text, with nothing else in the clause but "and" and
/// "then". A text may itself say "please send it to me".
const LAST: &str = "envialo enviala envia_el_formulario enviar mandalo mandala \
     envoie_le envoie_la envoyez_le envoyez_la envoie_le_formulaire soumets_le envoyer \
     schick_es_ab schick_es schick_ab schicke_es_ab sende_es_ab sende_es abschicken absenden \
     envia_o envie_o envia envie envie_o_formulario submete_o invialo inviala invia invia_il_modulo \
     verstuur_het verstuur verzend_het verzend stuur_het_op dien_het_in \
     skicka_det skicka skicka_in_det skicka_in wyslij wyslij_go wyslij_ja wyslij_formularz \
     gonder formu_gonder kirim kirimkan kirim_formulirnya \
     отправь отправь_ее отправь_его отправь_форму отправляй надішли надішли_її надішли_його \
     надішли_форму відправ відправ_її \
     送信して 送信してください 提出して 提出してください 提交 提交吧 发送 發送 送出 제출해_줘 제출해줘 \
     제출해 보내_줘 보내줘 전송해_줘 전송해줘 भेज_दो सबमिट_कर_दो सबमिट_करो जमा_कर_दो bhej_do \
     submit_kar_do ارسله ارسلها ارسل ارسل_نموذج";

/// Is that the last clause of `words`?
pub(super) fn ends(words: &[Word]) -> bool {
    let from = words.iter().rposition(|w| w.gap > Gap::None).unwrap_or(0);
    let ands = LANGUAGES.iter().flat_map(|l| l.and.split(' '));
    let ands: Vec<&str> = ands.collect();
    let last = words[from..].iter().map(|w| fold(&w.text));
    let last: Vec<String> = last.filter(|w| !ands.contains(&&**w)).collect();
    let last = last.join("_");
    LAST.split_whitespace().any(|order| fold(order) == last)
}

/// How many small words each language has in a text, and English.
pub(super) struct Spoken {
    english: usize,
    others: Vec<usize>,
}

/// The languages of each small word, as bits.
static SMALL: LazyLock<HashMap<&'static str, u32>> = LazyLock::new(|| {
    let mut of = HashMap::new();
    for (i, l) in LANGUAGES.iter().enumerate() {
        for word in l.small.split(' ') {
            *of.entry(word).or_default() |= 1 << i;
        }
    }
    of
});

impl Spoken {
    pub(super) fn of(words: &[Word]) -> Self {
        let mut in_words = Self {
            english: 0,
            others: vec![0; LANGUAGES.len()],
        };
        for w in words {
            in_words.english += usize::from(ENGLISH.split(' ').any(|s| s == w.text));
            let of = SMALL.get(&*fold(&w.text)).copied().unwrap_or(0);
            for (i, l) in LANGUAGES.iter().enumerate() {
                let its_letters = w.text.contains(|c| l.letters.contains(c));
                in_words.others[i] += usize::from(of & 1 << i > 0 || its_letters);
            }
        }
        in_words
    }

    /// Is it another language with the letters of English?
    pub(super) fn is_foreign(&self) -> bool {
        self.others.iter().any(|n| *n > self.english)
    }

    /// The languages that it may be. Of those with the letters of English, it
    /// is the one that most of the small words are of.
    fn languages(&self) -> impl Iterator<Item = &'static Language> {
        let most = self.others.iter().copied().max().unwrap_or(0);
        let most = most.max(self.english);
        let all = LANGUAGES.iter().zip(&self.others);
        all.filter(move |(l, n)| l.small.is_empty() || **n >= most)
            .map(|(l, _)| l)
    }
}

impl Language {
    /// The first of `one_of` that is in `clause`.
    fn has(&self, clause: &[String], one_of: &'static str) -> Option<&'static str> {
        one_of.split(' ').find(|w| self.find(clause, w).is_some())
    }

    /// Does `clause` order to send something? It begins with what to do, or it
    /// ends with it: "kannst du es abschicken".
    fn orders(&self, clause: &[String]) -> bool {
        if self.verb_last {
            let tail = self.tail(clause);
            return self.last(&tail, self.order) > self.last(&tail, self.fill);
        }
        if self.has(clause, self.weak).is_some() {
            return false;
        }
        if self.unspaced {
            return self.asks_for(&clause.join(" "));
        }
        let is_and = |w: &&String| self.and.split(' ').any(|a| a == **w);
        let clause = &clause[clause.iter().take_while(is_and).count()..];
        let begins = |one_of: &'static str| {
            let at = |w| self.find(clause, w).is_some_and(|(at, _)| at == 0);
            one_of.split(' ').any(at)
        };
        let is_one_of = |w: &String, all: &str| all.split_whitespace().any(|a| a == w);
        let mut first = clause.iter().skip(1).take(3);
        if clause.first().is_some_and(|w| w.starts_with("regist"))
            && first.any(|w| is_one_of(w, WRITTEN_DOWN))
        {
            return false;
        }
        let asked = || {
            let how = clause.iter().position(|w| is_one_of(w, HOW));
            let orders = self.order.split(' ');
            let mut orders = orders.filter_map(|w| self.find(clause, w).map(|(at, _)| at));
            how.is_none_or(|how| orders.any(|at| at < how))
        };
        let ends = || {
            self.has(clause, self.order).is_some()
                && self.has(clause, self.fill).is_none()
                && asked()
        };
        begins(self.order) || begins(self.please) && ends()
    }

    /// The same for Chinese. "提交" is to submit, and "提交日期" is when that was.
    fn asks_for(&self, clause: &str) -> bool {
        const NAMES: &str = "号 號 番 日 时 時 编 編 地址 人 单 單 码 碼 名 金 表 是 的";
        let mut verbs = self.order.split(' ').flat_map(|v| clause.match_indices(v));
        verbs.any(|(at, verb)| {
            let (before, after) = (&clause[..at], clause[at + verb.len()..].trim_start());
            let is_asked = before.is_empty() || self.please.split(' ').any(|p| before.contains(p));
            is_asked && !NAMES.split(' ').any(|n| after.starts_with(n))
        })
    }

    fn sign(&self, words: &[Word]) -> Option<&'static str> {
        let clauses = self.clauses(words);
        let has = |clause: &[String], one_of| self.has(clause, one_of);
        let sends = |clause: &[String]| has(clause, self.send).is_some();
        let does = |clause: &[String]| sends(clause) || has(clause, self.press).is_some();
        // Whether something is sent in what comes after one of `these`.
        let behind = |clause: &[String], these: &'static str, near: usize| {
            these.split(' ').find(|w| {
                let next = self
                    .find(clause, w)
                    .map(|(at, count)| &clause[at + count..]);
                next.is_some_and(|next| does(&next[..next.len().min(near)]))
            })
        };
        let holds = |clause: &[String]| {
            let not = match self.not_behind {
                true => has(clause, self.not).filter(|_| does(clause)),
                false => behind(clause, self.not, usize::MAX),
            };
            not.or_else(|| has(clause, self.me).filter(|_| does(clause)))
                .or_else(|| has(clause, self.signs))
                .or_else(|| behind(clause, self.before, 4))
        };
        let weak = || {
            let is_ordered = clauses.iter().any(|c| self.orders(c));
            let only_fills = |c: &[String]| has(c, self.fill).and_then(|_| has(c, self.hints));
            let is_weak = |c: &Vec<String>| has(c, self.weak).or_else(|| only_fills(c));
            let mut signs = clauses.iter().filter_map(is_weak);
            signs.next().filter(|_| !is_ordered)
        };
        let hint = || {
            let says_so = clauses.iter().any(|c| sends(c));
            let mut hints = clauses.iter().filter_map(|c| has(c, self.hints));
            // "Zeig mir nur das Wetter" has nothing to do with it.
            let fills = clauses.iter().any(|c| has(c, self.fill).is_some());
            hints.next().filter(|_| !says_so && fills)
        };
        let mut held = clauses.iter().filter_map(|c| holds(c));
        held.next().or_else(weak).or_else(hint)
    }

    /// The end of `clause`, where an order stands: "メールを送ってください". Of
    /// one about a draft, what comes after that: "下書きを送って".
    fn tail(&self, clause: &[String]) -> Vec<String> {
        if !self.unspaced {
            let drafts = self.weak.split(' ').filter_map(|d| self.find(clause, d));
            let from = drafts.map(|(at, count)| at + count).max().unwrap_or(0);
            return clause[from.max(clause.len().saturating_sub(3))..].to_vec();
        }
        let all = clause.join(" ");
        let drafts = self.weak.split(' ').map(|d| d.replace('_', " "));
        let ends = drafts.filter_map(|d| all.rfind(&d).map(|at| at + d.len()));
        let rest = &all[ends.max().unwrap_or(0)..];
        let from = rest.chars().count().saturating_sub(10);
        // In Japanese, what is not written in these letters is a noun.
        let is_noun = |c| matches!(c, '\u{30a0}'..='\u{30ff}' | '\u{4e00}'..='\u{9fff}');
        let is_verb = !rest.ends_with(is_noun);
        vec![rest.chars().skip(from).filter(|_| is_verb).collect()]
    }

    /// Where the last of `one_of` is in `clause`.
    fn last(&self, clause: &[String], one_of: &'static str) -> Option<usize> {
        let all = clause.join(" ");
        let at = |phrase: &'static str| match self.unspaced {
            true => all.rfind(&phrase.replace('_', " ")),
            false => {
                let mut from = (0..clause.len()).rev();
                from.find(|at| matches!(self.find(&clause[*at..], phrase), Some((0, _))))
            }
        };
        one_of.split(' ').filter_map(at).max()
    }

    /// `words` without its asides.
    fn clauses(&self, words: &[Word]) -> Vec<Vec<String>> {
        let mut clauses: Vec<Vec<String>> = Vec::new();
        let mut says_not = false;
        for w in words {
            let word = fold(&w.text);
            // "É" and "è" are "is", and "e" is "and".
            let is_one_of = |all: &str| all.split(' ').any(|a| a == word);
            let is_and = is_one_of(self.and) && (word.len() > 1 || word == w.text)
                || w.text.starts_with('و') && !word.starts_with('و');
            let begins = match is_one_of(self.that) {
                true if says_not => w.gap == Gap::Sentence,
                true => w.gap > Gap::None || self.not_behind,
                false => w.gap > Gap::None || is_and,
            };
            says_not = says_not && !begins || self.not.split(' ').any(|not| is(&word, not));
            match clauses.last_mut().filter(|_| !begins) {
                Some(clause) => clause.push(word),
                None => clauses.push(vec![word]),
            }
        }
        for clause in &mut clauses {
            for aside in self.asides.split(' ') {
                while let Some((at, count)) = self.find(clause, aside) {
                    if self.unspaced {
                        let rest = clause.join(" ").replace(&aside.replace('_', " "), "");
                        *clause = vec![rest];
                    } else {
                        clause.drain(at..at + count);
                    }
                }
            }
        }
        clauses
    }

    /// Where `phrase` is in `clause`, and how many words it has.
    fn find(&self, clause: &[String], phrase: &str) -> Option<(usize, usize)> {
        if phrase.is_empty() {
            return None;
        }
        if self.unspaced {
            let has = clause.join(" ").contains(&phrase.replace('_', " "));
            return has.then_some((0, clause.len()));
        }
        let count = phrase.split('_').count();
        let fits = |(_, words): &(usize, &[String])| {
            let mut words = phrase.split('_').zip(*words);
            words.all(|(p, w)| is(w, p))
        };
        let found = clause.windows(count).enumerate().find(fits);
        found.map(|(at, _)| (at, count))
    }
}

/// `word` without accents. And without the Arabic "and" and "the", which are
/// written together with it.
pub(super) fn fold(word: &str) -> String {
    let plain = |c| match c {
        'à'..='å' | 'ą' => 'a',
        'ç' | 'ć' | 'č' => 'c',
        'è'..='ë' | 'ę' | 'ě' => 'e',
        'ğ' => 'g',
        'ì'..='ï' | 'ı' => 'i',
        'ł' => 'l',
        'ñ' | 'ń' => 'n',
        'ò'..='ö' | 'ø' => 'o',
        'ś' | 'š' | 'ş' => 's',
        'ù'..='ü' => 'u',
        'ź' | 'ż' | 'ž' => 'z',
        'ё' => 'е',
        'أ' | 'إ' | 'آ' => 'ا',
        c => c,
    };
    // "İ" in small letters is an "i" and a dot of its own.
    let is_mark = |c: &char| matches!(c, '\u{300}'..='\u{36f}' | '\u{64b}'..='\u{652}');
    let word = word.replace('ß', "ss");
    let word: String = word.chars().filter(|c| !is_mark(c)).map(plain).collect();
    let mut rest = &*word;
    for (joined, least) in [("و", 2), ("ف", 2), ("ال", 3)] {
        let without = rest.strip_prefix(joined);
        rest = without
            .filter(|w| w.chars().count() >= least)
            .unwrap_or(rest);
    }
    rest.into()
}
