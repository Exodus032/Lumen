//! The tab of the developer tools themselves: their page is one of the
//! browser's own that runs script, and only in a tab the shell made for it.

use lumen_common::Url;
use lumen_common::inspect::ToolsMessage;

use crate::engine::{Content, Engine};

/// The page of the developer tools.
pub(crate) fn is_tools_page(url: &Url) -> bool {
    url.scheme() == "about" && url.path() == "devtools"
}

impl Engine {
    pub(crate) fn tools(&mut self, message: ToolsMessage) {
        if message == ToolsMessage::Grant {
            self.is_tools = true;
        } else if self.is_tools {
            // (All of a turn go together: [`Self::tell_tools`].)
            self.for_tools.push(message);
        }
    }

    /// Hand on what is for the page, if it is there.
    pub(crate) fn tell_tools(&mut self) {
        let here = matches!(&self.content, Content::Page(page)
            if page.script.is_some() && is_tools_page(&page.state.borrow().doc.url));
        if !here {
            return;
        }
        let messages = std::mem::take(&mut self.for_tools);
        self.with_script(|script| script.tools_messages(&messages));
    }
}
