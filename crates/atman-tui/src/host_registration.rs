#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HostRegistration {
    pub alias: String,
    pub endpoint: String,
    pub token_env: String,
}

pub enum HostRegistrationChange {
    Save {
        expected: Option<HostRegistration>,
        entry: HostRegistration,
    },
    ImportMany(Vec<HostRegistration>),
    Remove(HostRegistration),
}

pub struct HostRegistrationSaved {
    pub alias: String,
    pub registrations: Vec<HostRegistration>,
}
