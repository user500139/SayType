mod command;
pub(crate) mod llm;
pub(crate) use command::run_command;
use std::time::Duration;

pub(crate) const CALL_TIMEOUT: Duration = Duration::from_secs(60);
pub(crate) const MAX_RESPONSE: usize = 1024 * 1024;

pub(crate) fn http_client_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .timeout(CALL_TIMEOUT)
}

pub struct Output {
    pub text: String,
    pub diagnostics: String,
}
