//! What the engine does about content security policy violations
//! ([`lumen_common::csp`]): console messages, `securitypolicyviolation`
//! events and the reports a policy asks for.

use lumen_common::csp::send_reports;
use lumen_common::msg::{ConsoleLevel, ConsoleMessage, EngineEvent};
use lumen_common::script::ScriptHost as _;

use crate::engine::{Content, Engine};

impl Engine {
    /// Tell everybody about the violations since the last call.
    pub(crate) fn report_violations(&mut self) {
        let Content::Page(page) = &self.content else {
            return;
        };
        let (csp, client, url) = {
            let st = page.state.borrow();
            let Some(csp) = st.doc.csp.clone().filter(|csp| csp.pending()) else {
                return;
            };
            (csp, st.client(), st.doc.url.clone())
        };
        let (notes, violations) = csp.take();
        for text in notes {
            self.console(ConsoleLevel::Error, text);
        }
        let mut reports = Vec::new();
        for violation in &violations {
            if let Some(text) = &violation.message {
                let level = if violation.policy.report_only {
                    ConsoleLevel::Info
                } else {
                    ConsoleLevel::Error
                };
                self.console(level, text.clone());
            }
            reports.extend(csp.reports(violation, &url));
        }
        send_reports(self.services.fetcher.clone(), client, reports);
        // Without a realm nobody listens.
        if let Content::Page(page) = &self.content
            && let Some(script) = page.script.clone()
        {
            for violation in &violations {
                script.borrow_mut().security_violation(violation);
            }
        }
    }

    fn console(&self, level: ConsoleLevel, text: String) {
        self.emit(EngineEvent::Console(ConsoleMessage {
            level,
            text,
            source: None,
        }));
    }
}
