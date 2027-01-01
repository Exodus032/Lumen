//! The consent tools many sites share: what their parts are called, whatever
//! language they speak. The names are those the tools document or have kept
//! for years; the list is Lumen's own.

use crate::dom::ElementData;

/// One tool. Parts are `#id`, `.class` or `[attribute=value]`; `#id*` and
/// `.class*` name a beginning.
#[derive(Debug)]
pub struct Family {
    pub name: &'static str,
    /// The window or something around it.
    pub root: &'static [&'static str],
    /// Refuses everything.
    pub refuse: &'static [&'static str],
    /// Opens the choices.
    pub settings: &'static [&'static str],
    /// Keeps the choices.
    pub save: &'static [&'static str],
    /// The tool's own interface to refuse everything, for windows that show
    /// no such button.
    pub script: &'static str,
}

const PLAIN: Family = Family {
    name: "",
    root: &[],
    refuse: &[],
    settings: &[],
    save: &[],
    script: "",
};

pub(super) const FAMILIES: &[Family] = &[
    Family {
        name: "OneTrust",
        root: &[
            "#onetrust-consent-sdk",
            "#onetrust-banner-sdk",
            "#onetrust-pc-sdk",
        ],
        refuse: &["#onetrust-reject-all-handler", ".ot-pc-refuse-all-handler"],
        settings: &["#onetrust-pc-btn-handler"],
        save: &[".save-preference-btn-handler"],
        script: "OneTrust.RejectAll()",
    },
    Family {
        name: "Cookiebot",
        root: &["#CybotCookiebotDialog"],
        refuse: &[
            "#CybotCookiebotDialogBodyButtonDecline",
            "#CybotCookiebotDialogBodyLevelButtonLevelOptinDeclineAll",
        ],
        save: &["#CybotCookiebotDialogBodyLevelButtonLevelOptinAllowallSelection"],
        script: "Cookiebot.submitCustomConsent(false,false,false),Cookiebot.hide()",
        ..PLAIN
    },
    Family {
        name: "Didomi",
        root: &["#didomi-host", "#didomi-popup", "#didomi-notice"],
        refuse: &[
            "#didomi-notice-disagree-button",
            ".didomi-continue-without-agreeing",
        ],
        settings: &["#didomi-notice-learn-more-button"],
        script: "Didomi.setUserDisagreeToAll(),Didomi.notice.isVisible()&&Didomi.notice.hide()",
        ..PLAIN
    },
    Family {
        name: "Usercentrics",
        root: &[
            "#usercentrics-root",
            "#usercentrics-cmp-ui",
            "#uc-center-container",
            "#uc-main-dialog",
        ],
        refuse: &[
            "[data-testid=uc-deny-all-button]",
            "#uc-btn-deny-banner",
            "[data-action-type=deny]",
        ],
        settings: &[
            "[data-testid=uc-customize-button]",
            "[data-testid=uc-more-button]",
        ],
        save: &["[data-testid=uc-save-button]", "[data-action-type=save]"],
        script: "window.__ucCmp?__ucCmp.denyAllConsents().then(()=>__ucCmp.saveConsents&&__ucCmp.saveConsents()).then(()=>__ucCmp.closeCmp())\
                 :UC_UI.denyAllConsents().then(()=>UC_UI.closeCMP())",
    },
    Family {
        name: "Sourcepoint",
        root: &[
            "#sp_message_container*",
            ".sp_message_container*",
            ".message-container",
            "#notice",
        ],
        refuse: &[".sp_choice_type_13", ".sp_choice_type_REJECT_ALL"],
        settings: &[".sp_choice_type_12"],
        save: &[".sp_choice_type_SAVE_AND_EXIT"],
        ..PLAIN
    },
    Family {
        name: "Quantcast",
        root: &["#qc-cmp2-container", "#qc-cmp2-ui"],
        refuse: &["#disagree-btn"],
        settings: &["#more-options-btn"],
        ..PLAIN
    },
    Family {
        name: "TrustArc",
        root: &[
            "#truste-consent-track",
            "#trustarc-banner*",
            "#consent_blackbar",
            ".truste_box_overlay",
        ],
        refuse: &[
            "#truste-consent-required",
            ".rejectAll",
            ".declineAllButtonLower",
        ],
        settings: &["#truste-show-consent"],
        ..PLAIN
    },
    Family {
        name: "Google",
        root: &["#CXQnmb", ".fc-consent-root"],
        refuse: &["#W0wltc", ".fc-cta-do-not-consent"],
        settings: &["#VnjCcb", ".fc-cta-manage-options"],
        save: &[".fc-confirm-choices"],
        ..PLAIN
    },
    Family {
        name: "Osano",
        root: &[".osano-cm-window", ".osano-cm-dialog", ".cc-window"],
        refuse: &[".osano-cm-denyAll", ".osano-cm-deny", ".cc-deny"],
        save: &[".osano-cm-save"],
        ..PLAIN
    },
    Family {
        name: "Complianz",
        root: &["#cmplz-cookiebanner-container", ".cmplz-cookiebanner"],
        refuse: &[".cmplz-deny"],
        settings: &[".cmplz-view-preferences"],
        save: &[".cmplz-save-preferences"],
        script: "cmplz_deny_all()",
    },
    Family {
        name: "Klaro",
        root: &["#klaro", ".klaro"],
        refuse: &[".cn-decline", ".cm-btn-decline"],
        script: "(m=>{m.changeAll(false);m.saveAndApplyConsents()})(klaro.getManager())",
        ..PLAIN
    },
    Family {
        name: "CookieYes",
        root: &[
            ".cky-consent-container",
            ".cky-modal",
            "#cookie-law-info-bar",
        ],
        refuse: &[
            ".cky-btn-reject",
            "#cookie_action_close_header_reject",
            "#wt-cli-reject-btn",
        ],
        settings: &[".cky-btn-customize"],
        save: &[".cky-btn-preferences"],
        ..PLAIN
    },
    Family {
        name: "Iubenda",
        root: &["#iubenda-cs-banner"],
        refuse: &[".iubenda-cs-reject-btn"],
        settings: &[".iubenda-cs-customize-btn"],
        ..PLAIN
    },
    Family {
        name: "Axeptio",
        root: &["#axeptio_overlay"],
        refuse: &["#axeptio_btn_dismiss"],
        settings: &["#axeptio_btn_configure"],
        ..PLAIN
    },
    Family {
        name: "Tarteaucitron",
        root: &["#tarteaucitronRoot", "#tarteaucitronAlertBig"],
        refuse: &["#tarteaucitronAllDenied2", "#tarteaucitronAllDenied"],
        settings: &["#tarteaucitronCloseAlert"],
        ..PLAIN
    },
    Family {
        name: "consentmanager",
        root: &["#cmpbox", "#cmpwrapper"],
        refuse: &["#cmpwelcomebtnno", ".cmpboxbtnno"],
        settings: &["#cmpwelcomebtncustom", ".cmpboxbtncustom"],
        save: &["#cmpbntsavetxt", ".cmpboxbtnsave"],
        ..PLAIN
    },
    Family {
        name: "Borlabs",
        root: &["#BorlabsCookieBox", "#BorlabsCookieWidget"],
        refuse: &["[data-cookie-refuse]", ".brlbs-btn-accept-only-essential"],
        save: &["#CookieBoxSaveButton"],
        ..PLAIN
    },
    Family {
        name: "CookieFirst",
        root: &[".cookiefirst-root"],
        refuse: &["[data-cookiefirst-action=reject]"],
        settings: &["[data-cookiefirst-action=adjust]"],
        save: &["[data-cookiefirst-action=save]"],
        ..PLAIN
    },
    Family {
        name: "CookieScript",
        root: &["#cookiescript_injected"],
        refuse: &["#cookiescript_reject"],
        settings: &["#cookiescript_manage"],
        save: &["#cookiescript_save"],
        ..PLAIN
    },
    Family {
        name: "Termly",
        root: &["#termly-code-snippet-support"],
        refuse: &["[data-tid=banner-decline]"],
        ..PLAIN
    },
    Family {
        name: "CookieConsent",
        root: &["#cc-main", "#cc--main"],
        refuse: &["[data-role=necessary]", "#s-rall-bn"],
        settings: &["[data-role=show]"],
        save: &["[data-role=save]", "#s-sv-bn"],
        ..PLAIN
    },
    Family {
        name: "Shopify",
        root: &["#shopify-pc__banner"],
        refuse: &["#shopify-pc__banner__btn-decline"],
        settings: &["#shopify-pc__banner__btn-manage-prefs"],
        ..PLAIN
    },
    Family {
        name: "Amazon",
        root: &["#sp-cc"],
        refuse: &["#sp-cc-rejectall-link"],
        settings: &["#sp-cc-customize"],
        ..PLAIN
    },
    Family {
        name: "CivicUK",
        root: &["#ccc"],
        refuse: &["#ccc-reject-settings", "#ccc-notify-reject"],
        ..PLAIN
    },
];

/// Pages that are nothing but a cookie window.
pub fn whole_page(host: &str) -> bool {
    let (name, rest) = host.split_once('.').unwrap_or((host, ""));
    name == "consent"
        && ["google", "youtube"]
            .iter()
            .any(|own| rest.strip_prefix(own).is_some_and(|r| r.starts_with('.')))
}

/// Whether `el` is one of `parts`.
pub(super) fn is(el: &ElementData, parts: &[&str]) -> bool {
    let named = |name: &str, wanted: &str| match wanted.strip_suffix('*') {
        Some(start) => name.starts_with(start),
        None => name == wanted,
    };
    parts.iter().any(|part| {
        if let Some(id) = part.strip_prefix('#') {
            return el.id().is_some_and(|own| named(own, id));
        }
        if let Some(class) = part.strip_prefix('.') {
            return el.classes().any(|own| named(own, class));
        }
        let part = part.trim_matches(['[', ']']);
        match part.split_once('=') {
            Some((name, value)) => el.attr(name) == Some(value),
            None => el.has_attr(part),
        }
    })
}

/// The tool whose window `el` is.
pub(super) fn of(el: &ElementData) -> Option<&'static Family> {
    if el.id().is_none() && !el.has_attr("class") {
        return None;
    }
    FAMILIES.iter().find(|f| is(el, f.root))
}
