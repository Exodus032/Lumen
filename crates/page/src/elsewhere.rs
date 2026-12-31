//! The document of a navigation, for whoever fetches it before it is known
//! which engine shows it (lumen-site: every site has a process of its own).

use std::sync::{Arc, Mutex, PoisonError};

use lumen_common::csp::{Directive, FetchCheck};
use lumen_common::msg::{DownloadRequest, LoadKind, PostData};
use lumen_common::net::*;
use lumen_common::prefs::Prefs;
use lumen_common::security::Sandbox;
use lumen_common::{Error, Origin, Result, Url};

use crate::downloads::{Diverted, divert};
use crate::pipeline::no_document;

/// The request for the document of a tab.
pub struct DocumentRequest {
    pub request: Request,
    diverted: Arc<Mutex<Option<Diverted>>>,
}

/// What came of it.
pub enum Arrived {
    /// A document of this origin, or an error page (nobody's).
    Document(Result<Response>, Origin),
    /// A file, for a tab that goes on showing what it showed.
    Download(Box<DownloadRequest>),
    /// Nothing at all: the tab stays as it is.
    Nothing,
    /// The address is for another program.
    External(Url),
}

impl DocumentRequest {
    /// `sandbox`: the restrictions of the tab.
    pub fn new(
        url: &Url,
        kind: LoadKind,
        post: Option<&PostData>,
        initiator: &Initiator,
        sandbox: Sandbox,
        prefs: Prefs,
    ) -> DocumentRequest {
        let mut address = url.clone();
        address.set_fragment(None);
        let mut request = Request::get(address, Destination::Document);
        request.initiator = initiator.clone();
        if let Initiator::Origin(source) = initiator
            && let (Some(form), Some(csp)) = (&source.form, &source.csp)
            && kind == LoadKind::Normal
        {
            let mut check = FetchCheck::new(csp.clone(), Directive::FormAction);
            check.source.0 = form.to_string();
            request.checks.push(check);
        }
        if kind.is_reload() {
            request.cache = CacheMode::Reload;
        }
        request.sandboxed = sandbox.contains(Sandbox::ORIGIN);
        if let Some((referrer, policy)) = initiator.referrer() {
            request.referrer = Some(referrer.clone());
            request.referrer_policy = *policy;
        }
        if let Some(post) = post {
            request.method = Method::Post;
            request.body = Some(post.body.clone());
            request.cache = CacheMode::NoStore;
            let kind = ("Content-Type".to_owned(), post.content_type.clone());
            request.headers.push(kind);
        }
        let diverted = Arc::default();
        request.divert = Some(divert(
            Arc::clone(&diverted),
            !prefs.download_pdfs,
            post.is_none(),
        ));
        DocumentRequest { request, diverted }
    }

    /// Fetch it. Takes as long as the server does.
    pub fn run(self, fetcher: &dyn Fetcher, sandbox: Sandbox) -> Arrived {
        let mut response = fetcher.fetch(&self.request);
        if response == Err(Error::Diverted) {
            let slot = &mut *self.diverted.lock().unwrap_or_else(PoisonError::into_inner);
            match slot.take() {
                Some(Diverted::File(file)) => return Arrived::Download(file),
                Some(Diverted::Media(head)) => {
                    response = Ok(Response {
                        url: head.url,
                        status: head.status,
                        headers: head.headers,
                        body: Vec::new(),
                        tainting: head.tainting,
                    });
                }
                None => {}
            }
        }
        if let Err(Error::External(to)) = &response
            && let Ok(to) = Url::parse(to)
        {
            return Arrived::External(to);
        }
        let Ok(document) = &response else {
            return Arrived::Document(response, Origin::new_opaque());
        };
        if no_document(document) {
            return Arrived::Nothing;
        }
        let own = lumen_common::csp::Csp::of_response(
            &document.headers,
            &document.url,
            document.status,
        );
        let restrictions = own.map_or(Sandbox::NONE, |csp| csp.sandbox()) | sandbox;
        let origin = match restrictions.contains(Sandbox::ORIGIN) {
            true => Origin::new_opaque(),
            false => document.url.origin(),
        };
        Arrived::Document(response, origin)
    }
}
