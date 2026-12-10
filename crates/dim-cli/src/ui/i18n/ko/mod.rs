mod chrome;
mod failures;
pub(super) mod management;
mod plugins;
mod prompts;
mod providers;
mod runtime;

pub fn lookup(english: &str) -> Option<&'static str> {
    chrome::lookup(english)
        .or_else(|| failures::lookup(english))
        .or_else(|| prompts::lookup(english))
        .or_else(|| providers::lookup(english))
        .or_else(|| plugins::lookup(english))
        .or_else(|| runtime::lookup(english))
        .or_else(|| management::lookup(english))
}
