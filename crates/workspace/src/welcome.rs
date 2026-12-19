use gpui::{Global, actions};

#[derive(Default, Clone, Copy)]
pub struct WelcomeFeatures {
    pub git: bool,
    pub extensions: bool,
    pub agents: bool,
}

impl Global for WelcomeFeatures {}

pub struct WelcomeProfile(pub &'static str, pub &'static [&'static str]);
impl Global for WelcomeProfile {}

actions!(
    moon,
    [
        /// Show Home, the screen for windows without a project
        ShowWelcome,
        /// Import keymap and settings from another editor
        ConfigureEditor
    ]
);
