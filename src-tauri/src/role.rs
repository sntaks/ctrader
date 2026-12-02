use serde::{Deserialize, Serialize};
use specta::Type;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Master,
    Follower,
}

impl Role {
    pub const ALL: [Role; 2] = [Role::Master, Role::Follower];

    pub fn as_str(self) -> &'static str {
        match self {
            Role::Master => "master",
            Role::Follower => "follower",
        }
    }

    pub fn other(self) -> Role {
        match self {
            Role::Master => Role::Follower,
            Role::Follower => Role::Master,
        }
    }
}
