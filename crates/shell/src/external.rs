//! Opening an address in the program Windows has for it. The user is asked
//! first ([`crate::tabs`]); what may be asked for, `lumen_common::external`
//! decides.

/// Opens an address in its program.
pub type Launcher = fn(&str);

/// Stands in for a program in tests, headless and automated runs: says what
/// would have been opened.
pub fn report(url: &str) {
    eprintln!("lumen-external: {url}");
}

/// The name of the program for `scheme`, if there is one.
#[cfg(not(test))]
pub fn program(scheme: &str) -> Option<String> {
    crate::sys::program_for(scheme)
}

/// (What is installed here is none of a test's business.)
#[cfg(test)]
pub fn program(scheme: &str) -> Option<String> {
    matches!(scheme, "mailto" | "zoommtg" | "tel").then(|| format!("{scheme} program"))
}
