//! What the buttons and texts of cookie windows say, in the languages of the
//! sites. A label counts only when every word of it is known: "Reject and
//! subscribe" is no refusal, because nobody here knows "subscribe".

use std::collections::HashMap;
use std::sync::LazyLock;

/// What a label offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Says {
    /// Everything optional is refused.
    Refuse,
    /// "No", "No thanks": a refusal where the other button accepts.
    No,
    /// Everything, or something optional, is accepted.
    Accept,
    /// It shows more choices.
    Settings,
    /// What is chosen now is kept.
    Save,
    /// The purposes the site claims a "legitimate interest" in.
    Interests,
    Close,
    /// Words nobody here knows, or that say two things.
    Unclear,
}

const REFUSE: u32 = 1;
const ACCEPT: u32 = 1 << 1;
const NECESSARY: u32 = 1 << 2;
const ONLY: u32 = 1 << 3;
const WITHOUT: u32 = 1 << 4;
const NOT: u32 = 1 << 5;
const ALL: u32 = 1 << 6;
/// Optional, additional, unnecessary.
const OPTIONAL: u32 = 1 << 7;
const SETTINGS: u32 = 1 << 8;
/// Goes with settings, says nothing alone.
const MORE: u32 = 1 << 9;
const SAVE: u32 = 1 << 10;
const CHOSEN: u32 = 1 << 11;
const CLOSE: u32 = 1 << 12;
const GO_ON: u32 = 1 << 13;
const OR: u32 = 1 << 14;
/// Says nothing: articles, "cookies", "purposes".
const FILL: u32 = 1 << 15;
const THANKS: u32 = 1 << 16;
const OPT: u32 = 1 << 17;
const OUT: u32 = 1 << 18;
const LEGITIMATE: u32 = 1 << 19;
const INTEREST: u32 = 1 << 20;
const USE: u32 = 1 << 21;
/// "Agreement" and the like: nothing given, unless without "without".
const AGREEMENT: u32 = 1 << 22;
const EXCEPT: u32 = 1 << 23;

/// Folded words ([`fold`]) and what they are. One word may be two things in
/// two languages.
const WORDS: &[(u32, &str)] = &[
    (
        REFUSE,
        "reject rejects decline refuse deny disagree disallow object \
         ablehnen ablehne verweigern verweigere widersprechen \
         refuser refuse rejeter rejette decliner interdire \
         rifiuta rifiutare rifiuto nega negare rechazar rechazo rechaza denegar \
         rejeitar recusar rejeito weigeren weiger afwijzen afwijs \
         odrzuc odmow avvisa neka avvis avsla afvis hylkaa kiella odmitnout odmietnut \
         elutasit elutasitom elutasitasa respinge refuz refuza reddet zavrni odbij \
         отклонить отклонить відхилити отхвърляне απορριψη",
    ),
    (
        ACCEPT,
        "accept accepting allow agree agreeing agreed consent consenting ok okay enable \
         akzeptieren akzeptiere zustimmen zustimme erlauben annehmen zulassen einverstanden \
         einwilligen einwillige \
         accepter accepte acceptant autoriser consentir \
         accetta accetto accettare acconsento acconsentire consenti consentire permetti \
         aceptar acepto acepta permitir consentir consiento \
         aceitar aceito accepteren accepteer akkoord toestaan \
         akceptuj akceptuje zaakceptuj zezwol zgadzam acceptera godkann tillat \
         accepter godkend tillad godta aksepter hyvaksy salli prijmout povolit souhlasim \
         prijat elfogadom elfogadas accept kabul",
    ),
    (
        AGREEMENT,
        "consent agreement zustimmung einwilligung einverstandnis consentement accord consenso \
         consentimiento consentimento toestemming samtycke samtykke zgody",
    ),
    (
        NECESSARY,
        "necessary essential essentials required strictly mandatory technically \
         notwendig notwendige notwendigen notwendiger erforderlich erforderliche erforderlichen \
         essenziell essenzielle essenziellen essentiell essentielle essentiellen technisch technische \
         technischen technologisch unbedingt zwingend benotigte benotigten \
         necessaire necessaires essentiel essentiels essentielles obligatoires strictement \
         requis techniquement \
         necessari necessario necessarie essenziali tecnici tecnicamente strettamente \
         necesarias necesaria necesarios esenciales tecnicas estrictamente \
         necessarios essenciais noodzakelijk noodzakelijke essentiele strikt vereiste \
         niezbedne wymagane nodvandiga nodvandig nodvendige nodvendig valttamattomat \
         nezbytne nutne szukseges necesare zorunlu",
    ),
    (
        ONLY,
        "only just nur lediglich ausschliesslich seulement uniquement solo soltanto \
         esclusivamente solamente unicamente unicamente exclusivamente alleen uitsluitend slechts \
         tylko endast bara enbart kun bare vain pouze jen csak numai doar somente apenas yalnizca",
    ),
    (
        WITHOUT,
        "without ohne sans senza sin zonder bez utan uden uten ilman sem",
    ),
    (
        NOT,
        "not don t dont do won doesn nicht keine kein nein no non non ne pas pas n nao nao niet geen nie \
         inte ikke ei ne nem nu",
    ),
    (
        ALL,
        "all everything any every alle alles allen allem samtliche tout tous toutes toute \
         tutti tutto tutte todo todos todas tudo wszystkie wszystko alla allt alt allt kaikki \
         vsechny vse vsetky osszes mindet toate tumunu",
    ),
    (
        OPTIONAL,
        "optional nonessential unnecessary additional extra nonnecessary other others further \
         optionale optionalen zusatzliche zusatzlichen weitere weiteren unnotige \
         facultatifs facultatives optionnels optionnel supplementaires \
         facoltativi opzionali opcionales opcional adicionales optionele aanvullende \
         opcjonalne valgfrie valfria valinnaiset volitelne",
    ),
    (
        SETTINGS,
        "settings setting preferences preference options option manage managing customize customise \
         configure configuration choices choose personalize personalise adjust \
         einstellungen einstellung cookieeinstellungen datenschutzeinstellungen anpassen verwalten \
         optionen konfigurieren individuell individuelle praferenzen auswahlen \
         privatsphareeinstellungen \
         parametrer parametres parametre personnaliser gerer configurer choisir reglages preferences \
         personalizza personalizzare gestisci gestire preferenze impostazioni opzioni configura \
         scegli configurar configuracion configuraciones gestionar preferencias opciones \
         personalizar ajustes administrar ajustar \
         configuracoes gerir gerenciar instellingen voorkeuren beheren beheer aanpassen instellen \
         ustawienia zarzadzaj dostosuj installningar hantera anpassa indstillinger tilpas \
         innstillinger tilpass administrer asetukset muokkaa nastaveni upravit prisposobit \
         beallitasok setari ayarlar",
    ),
    (
        MORE,
        "more advanced erweiterte avanzate avancees avanzadas zaawansowane details detail show see view open review change edit let me centre center panel \
         mehr anzeigen zeigen ansehen andern \
         plus d afficher voir modifier detail details \
         piu mostra dettagli vedi modifica mas mostrar ver detalles \
         meer tonen weergeven wijzigen mais",
    ),
    (
        SAVE,
        "save confirm submit apply speichern bestatigen bestatige ubernehmen sichern \
         enregistrer valider confirmer sauvegarder appliquer salva salvare conferma confermare applica \
         guardar confirmar aplicar salvar opslaan bevestigen bevestig zapisz potwierdz \
         spara bekrafta gem bekraeft lagre bekreft tallenna vahvista ulozit potvrdit mentes salveaza",
    ),
    (
        CHOSEN,
        "selection selected choice choices current chosen auswahl ausgewahlte ausgewahlten gewahlte \
         selection choix selezione selezionati selezionate scelte seleccion seleccionadas \
         seleccionados eleccion elecciones selecao escolhas selectie geselecteerde keuze keuzes \
         wybor wybrane wybory val urval valg valgte valinnat vyber",
    ),
    (
        CLOSE,
        "close exit leave finish schliessen beenden verlassen fermer quitter chiudi chiudere esci \
         cerrar salir fechar sluiten zamknij stang luk lukk sulje zavrit",
    ),
    (
        GO_ON,
        "continue proceed go on carry browsing browse weiter fortfahren fortsetzen weitersurfen surfen \
         continuer poursuivre navigation continua continuare prosegui proseguire navigazione \
         navigare continuar seguir navegando navegar doorgaan verder kontynuuj przejdz \
         fortsatt fortsaet fortsett jatka pokracovat",
    ),
    (OR, "or oder ou o u of lub eller tai nebo"),
    (
        FILL,
        "cookie cookies tracker trackers tracking purposes purpose the to i we of for and with my your \
         these this please a technologies vendors partners data website site privacy \
         und die der das den dem zu ich mit diese dieser bitte zwecke datenschutz seite setzen \
         et les le la l de des du un une mes vos votre je j traceurs a au aux avec finalites cookies \
         il i gli lo e mie miei mia dei delle di tuoi consensi \
         las los el y mis mi sus su en con rastreo \
         os as e meus de het een mijn en pliki plikow cookie na i z \
         jag och for jeg og sie ze evasteet evasteita soubory cookies",
    ),
    (
        USE,
        "use using verwenden verwende utiliser usa usare usar utilizar gebruik gebruiken",
    ),
    (
        THANKS,
        "thanks thank you danke merci grazie gracias obrigado bedankt tack tak takk",
    ),
    (OPT, "opt"),
    (OUT, "out"),
    (
        EXCEPT,
        "except but ausser sauf tranne salvo excepto behalve",
    ),
    (
        LEGITIMATE,
        "legitimate berechtigte berechtigtes berechtigten legitime legitimes legittimo legittimi \
         legitimo legitimos gerechtvaardigd gerechtvaardigde",
    ),
    (
        INTEREST,
        "interest interests interesse interessen interet interets interessi interes intereses \
         belang belangen",
    ),
];

/// Labels of languages without spaces between words.
const WHOLE: &[(Says, &str)] = &[
    (
        Says::Refuse,
        "すべて拒否|すべて拒否する|拒否|拒否する|全て拒否|同意しない|必須cookieのみ|必須のみ|全部拒绝|拒绝|拒绝全部|全部拒絕|拒絕|모두거부|거부|거부하기",
    ),
    (
        Says::Accept,
        "すべて許可|すべて同意|同意する|同意|許可|すべて受け入れる|全部接受|接受|同意并继续|모두동의|동의|모두허용",
    ),
    (Says::Settings, "設定|cookie設定|设置|管理选项|설정"),
];

/// Lower case, without accents.
pub(super) fn fold(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars().flat_map(char::to_lowercase) {
        let plain = match c {
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ą' | 'ă' | 'ā' => 'a',
            'ç' | 'ć' | 'č' => 'c',
            'ď' => 'd',
            'è' | 'é' | 'ê' | 'ë' | 'ę' | 'ě' | 'ē' => 'e',
            'ì' | 'í' | 'î' | 'ï' | 'ı' => 'i',
            'ł' => 'l',
            'ñ' | 'ń' | 'ň' => 'n',
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ő' => 'o',
            'ř' => 'r',
            'ś' | 'š' | 'ș' | 'ş' => 's',
            'ť' | 'ț' => 't',
            'ù' | 'ú' | 'û' | 'ü' | 'ů' | 'ű' => 'u',
            'ý' => 'y',
            'ź' | 'ż' | 'ž' => 'z',
            'ß' => {
                out.push_str("ss");
                continue;
            }
            'æ' => {
                out.push_str("ae");
                continue;
            }
            'œ' => {
                out.push_str("oe");
                continue;
            }
            // (Soft hyphens, combining accents.)
            '\u{ad}' | '\u{200b}' | '\u{300}'..='\u{36f}' => continue,
            c => c,
        };
        out.push(plain);
    }
    out
}

fn words(folded: &str) -> impl Iterator<Item = &str> {
    folded
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
}

fn meaning(word: &str) -> u32 {
    // (Made when the first window is there to be read.)
    static ALL: LazyLock<HashMap<&str, u32>> = LazyLock::new(|| {
        let mut all = HashMap::new();
        for (kind, list) in WORDS {
            for word in list.split_ascii_whitespace() {
                *all.entry(word).or_insert(0) |= kind;
            }
        }
        all
    });
    ALL.get(word).copied().unwrap_or(0)
}

/// What a button named `label` offers.
pub(super) fn says(label: &str) -> Says {
    // (Nothing that long is a button's name.)
    if label.len() > 160 {
        return Says::Unclear;
    }
    let folded = fold(label);
    let joined: String = folded.chars().filter(|c| c.is_alphanumeric()).collect();
    if !joined.is_empty() && !joined.is_ascii() {
        let whole = WHOLE.iter().find(|w| w.1.split('|').any(|w| w == joined));
        if let Some((says, _)) = whole {
            return *says;
        }
    }
    let (mut all, mut count, mut unknown) = (0, 0, false);
    // (What a word can only be, and whether one accepts that does not just
    // name the thing: "Consent settings".)
    let (mut sure, mut gives) = (0, false);
    for word in words(&folded) {
        let kind = meaning(word);
        unknown |= kind == 0;
        all |= kind;
        gives |= kind & ACCEPT != 0 && kind & AGREEMENT == 0;
        if kind.is_power_of_two() {
            sure |= kind;
        }
        count += 1;
    }
    if count == 0 || count > 14 {
        return Says::Unclear;
    }
    let has = |kind: u32| all & kind != 0;
    // (An "accept" among words unknown still accepts.)
    if unknown {
        return match sure & ACCEPT != 0 && !has(REFUSE | NOT | WITHOUT | NECESSARY) {
            true => Says::Accept,
            false => Says::Unclear,
        };
    }
    if has(LEGITIMATE) && has(INTEREST) && !has(REFUSE | ACCEPT | SAVE) {
        return Says::Interests;
    }
    if has(SAVE) {
        // ("Reject and save" is as good as either.)
        return match (has(REFUSE), sure & ACCEPT != 0) {
            (_, true) => Says::Unclear,
            (true, _) => Says::Refuse,
            (false, _) => Says::Save,
        };
    }
    if has(OR) && has(SETTINGS) && (has(REFUSE) || has(ACCEPT)) {
        return Says::Settings;
    }
    if has(AGREEMENT) && has(SETTINGS) && !gives && !has(REFUSE | NOT | WITHOUT) {
        return Says::Settings;
    }
    let accepts = has(ACCEPT);
    if has(REFUSE) {
        if (accepts && !has(AGREEMENT)) || has(SETTINGS | MORE) && !has(FILL | ALL) {
            return Says::Unclear;
        }
        // "Reject non-essential cookies", but not "Do not reject".
        let good = !has(NOT) || has(NECESSARY | OPTIONAL);
        return if good { Says::Refuse } else { Says::Unclear };
    }
    if has(OPT) && has(OUT) {
        return match has(NOT | ACCEPT) {
            true => Says::Unclear,
            false => Says::Refuse,
        };
    }
    if has(WITHOUT) {
        // "Continue without accepting", "Weiter ohne Einwilligung".
        return match has(ACCEPT | AGREEMENT) && !has(NECESSARY | NOT) {
            true => Says::Refuse,
            false => Says::Unclear,
        };
    }
    if has(NECESSARY) {
        let clean = !has(NOT | OPTIONAL | SETTINGS | EXCEPT);
        let whole = has(ONLY) || (has(ACCEPT | USE | GO_ON) && !has(ALL));
        return if clean && whole {
            Says::Refuse
        } else {
            Says::Unclear
        };
    }
    if has(NOT) {
        return match () {
            // "I do not agree", "Nicht zustimmen".
            () if accepts && !has(ALL | ONLY | OPTIONAL | SETTINGS) => Says::Refuse,
            () if !accepts && !has(!(NOT | THANKS | FILL | OR)) => Says::No,
            () => Says::Unclear,
        };
    }
    if accepts {
        // "Allow selection".
        let chosen = has(CHOSEN) && !has(ALL);
        return if chosen { Says::Save } else { Says::Accept };
    }
    if sure & SETTINGS != 0 || has(SETTINGS) && !has(CHOSEN) {
        return Says::Settings;
    }
    if has(SETTINGS) {
        return Says::Settings;
    }
    if has(CLOSE) && !has(GO_ON | OPTIONAL) {
        return Says::Close;
    }
    Says::Unclear
}

/// A switch whose row says `text` is for what the site cannot do without.
pub(super) fn is_necessary(text: &str) -> bool {
    let folded = fold(text);
    let always = [
        "always active",
        "always on",
        "immer aktiv",
        "toujours actif",
        "sempre attiv",
    ];
    let always = always.into_iter().chain(["siempre activ", "altijd actief"]);
    let mut always = always;
    if always.any(|a| folded.contains(a)) {
        return true;
    }
    // (The first words: a long text mentions much.)
    let kinds = words(&folded).take(4).map(meaning);
    let all = kinds.fold(0, |all, kind| all | kind);
    all & NECESSARY != 0 && all & (NOT | OPTIONAL) == 0
}

/// `text`, folded, is about cookies or what sites do with the user's data.
pub(super) fn is_about_cookies(folded: &str) -> bool {
    let has = |words: &[&str]| words.iter().any(|w| folded.contains(w));
    has(&["cookie", "traceurs", "クッキー"])
        || (has(&[
            "consent",
            "einwillig",
            "zustimm",
            "privacy",
            "personal data",
            "personenbezogen",
            "donnees personnelles",
            "dati personali",
            "datos personales",
            "consenso",
            "consentim",
            "dane osobowe",
            "개인정보",
        ]) && has(&[
            "partner",
            "advert",
            "tracking",
            "werbung",
            "werbe",
            "publicit",
            "pubblicit",
            "publicid",
            "zwecke",
            "purposes",
            "finalit",
            "reklam",
        ]))
}

/// `text`, folded, sells something: pay, or agree. That choice is the user's.
pub(super) fn sells(folded: &str) -> bool {
    const STEMS: &[&str] = &[
        "subscri",
        "abonn",
        "abbon",
        "suscri",
        "assinatura",
        "assine",
        "subskry",
        "subskryp",
        "prenumer",
        "contentpass",
        "werbefrei",
        "kostenpflicht",
        "paywall",
        "purabo",
        "previdplat",
        "predplat",
        "elofizet",
        "tilaa",
        "tilaus",
    ];
    const WORDS: &[&str] = &[
        "abo", "pur", "pay", "paying", "bezahlen", "zahlen", "payer", "payant", "pagare", "pagar",
        "pago", "premium", "betalen", "betala", "betal", "zaplac", "freepass",
    ];
    // ("Already subscribed? Sign in" sells nothing.)
    const HAVE: &[&str] = &[
        "already subscribed",
        "already a subscriber",
        "deja abonne",
        "bereits abonnent",
        "schon abonnent",
        "gia abbonat",
        "ya eres suscriptor",
        "eres suscriptor",
    ];
    if let Some(have) = HAVE.iter().find(|have| folded.contains(**have)) {
        return sells(&folded.replace(have, " "));
    }
    if words(folded).any(|w| WORDS.contains(&w) || STEMS.iter().any(|s| w.starts_with(s))) {
        return true;
    }
    if folded.contains("ad free") || folded.contains("ad-free") || folded.contains("ohne werbung") {
        return true;
    }
    // A price.
    let digit = |text: &str, before: bool| {
        let near: Vec<char> = match before {
            true => text.chars().rev().take(2).collect(),
            false => text.chars().take(2).collect(),
        };
        near.iter().any(char::is_ascii_digit)
    };
    let signs = ["€", "$", "£", "zł", " eur ", " euro ", " chf ", " kr "];
    signs.iter().any(|sign| {
        folded
            .match_indices(sign)
            .any(|(at, s)| digit(&folded[..at], true) || digit(&folded[at + s.len()..], false))
    })
}

/// The name of what the user clicked: a way to the cookie settings, which
/// they want to see.
pub(super) fn leads_to_cookies(text: &str) -> bool {
    let folded = fold(text);
    [
        "cookie",
        "consent",
        "privacy",
        "datenschutz",
        "privatsph",
        "confidentialite",
        "zustimm",
        "tracking",
        "einwillig",
    ]
    .iter()
    .any(|w| folded.contains(w))
}

/// No word of `label` is known here: a tool's own button in another language.
pub(super) fn is_foreign(label: &str) -> bool {
    let folded = fold(label);
    words(&folded).all(|w| meaning(w) & !(FILL | OR | ALL) == 0) && !sells(&folded)
}

/// `text`, folded, asks whether to refuse: "no" would accept.
pub(super) fn asks_to_refuse(folded: &str) -> bool {
    let mut questions = folded
        .split_inclusive(['?', '.', '!'])
        .filter(|s| s.ends_with('?'));
    questions.any(|question| {
        let all = words(question).fold(0, |all, w| all | meaning(w));
        all & (REFUSE | OPT) != 0 && all & ACCEPT == 0
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[track_caller]
    fn all(say: Says, labels: &[&str]) {
        let wrong: Vec<_> = labels
            .iter()
            .filter(|l| says(l) != say)
            .map(|l| (l, says(l)))
            .collect();
        assert!(wrong.is_empty(), "not {say:?}: {wrong:?}");
    }

    #[test]
    fn refusals_in_the_languages_of_the_sites() {
        all(
            Says::Refuse,
            &[
                "Reject all",
                "REJECT ALL",
                "Reject All Cookies",
                "Reject",
                "Decline",
                "Decline all",
                "Decline optional cookies",
                "Reject non-essential cookies",
                "Reject additional cookies",
                "Reject optional cookies",
                "Reject non-essential",
                "Reject All and Close",
                "Deny",
                "Deny all",
                "I disagree",
                "DISAGREE",
                "I do not accept",
                "Do not consent",
                "Don\u{2019}t allow",
                "Do not allow",
                "Accept necessary only",
                "Accept only necessary cookies",
                "Accept only essential cookies",
                "Only necessary",
                "Only essential cookies",
                "Necessary cookies only",
                "Use necessary cookies only",
                "Use essential cookies only",
                "Strictly necessary only",
                "Required only",
                "Essential cookies only",
                "Allow necessary cookies",
                "Accept essential cookies",
                "Continue without accepting",
                "Continue without accepting →",
                "Opt out",
                "Opt-out of all",
                "Reject all except necessary",
                "Alle ablehnen",
                "Ablehnen",
                "Alles ablehnen",
                "Cookies ablehnen",
                "Optionale Cookies ablehnen",
                "Nicht notwendige Cookies ablehnen",
                "Nur notwendige Cookies",
                "Nur notwendige",
                "Nur erforderliche Cookies akzeptieren",
                "Nur technisch notwendige Cookies",
                "Nur essenzielle Cookies akzeptieren",
                "Nur essenzielle Cookies erlauben",
                "Notwendige Cookies akzeptieren",
                "Nicht zustimmen",
                "Weiter ohne Einwilligung",
                "Weiter ohne Zustimmung",
                "Ohne Einwilligung fortfahren",
                "Tout refuser",
                "Je refuse",
                "Refuser",
                "Refuser tout",
                "Refuser les cookies",
                "Continuer sans accepter",
                "Continuer sans consentir",
                "Cookies nécessaires uniquement",
                "Ne pas accepter",
                "Rifiuta",
                "Rifiuta tutto",
                "Rifiuta tutti",
                "Rifiuta tutti i cookie",
                "Continua senza accettare",
                "Solo cookie necessari",
                "Solo necessari",
                "Accetta solo i cookie necessari",
                "Non accetto",
                "Rechazar",
                "Rechazar todo",
                "Rechazar todas las cookies",
                "Continuar sin aceptar",
                "Solo cookies necesarias",
                "Aceptar solo necesarias",
                "No aceptar",
                "Alles weigeren",
                "Alleen noodzakelijke cookies",
                "Odrzuć wszystkie",
                "Nie zgadzam się",
                "Avvisa alla",
                "Endast nödvändiga",
                "Kun nødvendige",
                "Afvis alle",
                "Rejeitar tudo",
                "すべて拒否",
                "全部拒绝",
                "모두 거부",
            ],
        );
        all(
            Says::No,
            &[
                "No",
                "No thanks",
                "No, thank you",
                "Nein",
                "Nein, danke",
                "Non merci",
                "No grazie",
                "No, gracias",
            ],
        );
    }

    #[test]
    fn whatever_else_a_refusal_does_makes_it_none() {
        all(
            Says::Unclear,
            &[
                "Reject and subscribe",
                "Reject all and subscribe",
                "Reject and pay",
                "Refuser et s'abonner",
                "Rifiuta e abbonati",
                "Rechazar y suscribirse",
                "Ablehnen und Abo abschließen",
                "Mit Werbung ablehnen",
                "Weiter ohne Werbung",
                "Continue without ads",
                "Reject offer",
                "Reject cookies and sign up",
                "Decline and log in",
                "Do not reject",
                "Nicht ablehnen",
                "Accept all, not only necessary",
                "Necessary and optional cookies",
                "Notwendige Cookies",
                "Necessary",
                "Reject or accept",
                "Accept or reject",
                "Continue",
                "Weiter",
                "Learn more",
                "",
                "×",
                "No subscription",
                "No thanks, take me to the offer",
            ],
        );
    }

    #[test]
    fn what_accepts_is_told_apart() {
        all(
            Says::Accept,
            &[
                "Accept all",
                "Accept",
                "I agree",
                "OK",
                "Allow all cookies",
                "Agree & continue",
                "Accept and subscribe",
                "Alle akzeptieren",
                "Zustimmen und weiter",
                "Zustimmen",
                "Einverstanden",
                "Tout accepter",
                "J'accepte",
                "Accepter & fermer",
                "Accetta tutti",
                "Accetto",
                "Aceptar todo",
                "Aceptar y continuar",
                "Alles accepteren",
                "Accept optional cookies",
                "すべて許可",
            ],
        );
    }

    #[test]
    fn ways_to_the_settings_and_out_of_them() {
        all(
            Says::Settings,
            &[
                "Settings",
                "Cookie settings",
                "Manage preferences",
                "Manage options",
                "More options",
                "Customize",
                "Customise choices",
                "Let me choose",
                "Manage cookies",
                "Manage Cookies or Reject All",
                "Einstellungen",
                "Cookie-Einstellungen",
                "Einstellungen verwalten",
                "Mehr Optionen",
                "Individuelle Datenschutzeinstellungen",
                "Paramétrer les cookies",
                "Personnaliser",
                "Gérer les cookies",
                "Gestisci preferenze",
                "Personalizza",
                "Configurar",
                "Configurar cookies",
                "Más opciones",
                "Instellingen aanpassen",
                "Consent settings",
                "Manage consent",
                "Ustawienia zaawansowane",
            ],
        );
        all(
            Says::Save,
            &[
                "Save",
                "Save settings",
                "Save & exit",
                "Save and close",
                "Confirm my choices",
                "Confirm choices",
                "Allow selection",
                "Accept selected",
                "Auswahl speichern",
                "Auswahl bestätigen",
                "Auswahl erlauben",
                "Einstellungen speichern",
                "Enregistrer",
                "Valider mes choix",
                "Salva preferenze",
                "Conferma le mie scelte",
                "Guardar configuración",
                "Confirmar mis preferencias",
                "Selectie opslaan",
            ],
        );
        all(
            Says::Interests,
            &[
                "Legitimate interest",
                "Legitimate interests",
                "Berechtigtes Interesse",
                "Intérêt légitime",
            ],
        );
        all(
            Says::Unclear,
            &["Save and accept all", "Alle akzeptieren und speichern"],
        );
        all(Says::Close, &["Close", "Schließen", "Fermer"]);
    }

    #[test]
    fn prices_and_subscriptions() {
        for text in [
            "Mit Werbung weiterlesen oder PUR-Abo für 3,99 € im Monat",
            "Lire avec publicité ou s'abonner",
            "Only £2.99 a month",
            "Accetta i cookie o abbonati",
            "Accept or subscribe",
            "nur 4,99 EUR im Monat",
            "Reject and pay",
            "Already subscribed? Sign in, or subscribe",
        ] {
            assert!(sells(&fold(text)), "{text}");
        }
        for text in [
            "We and our 842 partners use cookies to process your personal data",
            "Wir und unsere 203 Partner verwenden Cookies für die Zwecke",
            "Your purpose, our purposes: pursue",
            "We use cookies. Already subscribed? Sign in",
        ] {
            assert!(!sells(&fold(text)), "{text}");
        }
    }

    #[test]
    fn what_a_window_is_about() {
        for text in [
            "We use cookies",
            "Nous utilisons des traceurs",
            "We and our partners need your consent",
            "Wir bitten um Ihre Einwilligung für folgende Zwecke",
        ] {
            assert!(is_about_cookies(&fold(text)), "{text}");
        }
        for text in [
            "Share your location?",
            "I consent to being called back",
            "Subscribe to our newsletter",
        ] {
            assert!(!is_about_cookies(&fold(text)), "{text}");
        }
        assert!(is_necessary("Strictly necessary cookies"));
        assert!(is_necessary("Functional Always active"));
        assert!(!is_necessary("Marketing cookies"));
        assert!(!is_necessary("Non-essential"));
    }
}
