use serde_json::Value;

use crate::authorization::{AuthorizationPolicy, Resource};
use crate::error::LensError;
use crate::identity::{AgentIdentity, AgentIdentityStore, IssuedAgent};
use crate::profile_store::{Profile, ProfileStore};
use crate::session_store::{SessionRecord, SessionStore};

pub struct AuthorizedRuntime {
    pub identities: AgentIdentityStore,
    pub policy: AuthorizationPolicy,
    pub profiles: ProfileStore,
    pub sessions: SessionStore,
}

impl AuthorizedRuntime {
    pub fn with_parts(
        identities: AgentIdentityStore,
        policy: AuthorizationPolicy,
        profiles: ProfileStore,
        sessions: SessionStore,
    ) -> Self {
        Self {
            identities,
            policy,
            profiles,
            sessions,
        }
    }

    pub fn issue_agent(&self, label: &str) -> Result<IssuedAgent, LensError> {
        self.identities.issue(label)
    }

    pub fn authenticate(&self, token: Option<&str>) -> Result<AgentIdentity, LensError> {
        self.identities.require_token(token)
    }

    pub fn create_profile(&mut self, token: Option<&str>, name: &str) -> Result<Profile, LensError> {
        let agent = self.authenticate(token)?;
        self.policy.require(
            Some(&agent.agent_id),
            "profile.create",
            &Resource::new("profile", name, Some(&agent.agent_id)),
        )?;
        self.profiles.create_with_owner(name, Some(&agent.agent_id))
    }

    pub fn select_profile(&mut self, token: Option<&str>, name: &str) -> Result<Profile, LensError> {
        let agent = self.authenticate(token)?;
        let profile = self.profiles.get(name)?;
        self.policy.require(
            Some(&agent.agent_id),
            "profile.select",
            &Resource::new("profile", name, profile.owner_agent_id.as_deref()),
        )?;
        Ok(profile)
    }

    pub fn delete_profile(
        &mut self,
        token: Option<&str>,
        name: &str,
        confirm: bool,
    ) -> Result<Value, LensError> {
        let agent = self.authenticate(token)?;
        let profile = self.profiles.get(name)?;
        self.policy.require(
            Some(&agent.agent_id),
            "profile.delete",
            &Resource::new("profile", name, profile.owner_agent_id.as_deref()),
        )?;
        self.profiles.delete(name, confirm)
    }

    pub fn create_session(
        &mut self,
        token: Option<&str>,
        profile: Option<&str>,
        ephemeral: bool,
        mode: &str,
    ) -> Result<SessionRecord, LensError> {
        let agent = self.authenticate(token)?;
        if let Some(profile_name) = profile {
            let record = self.profiles.get(profile_name)?;
            self.policy.require(
                Some(&agent.agent_id),
                "session.control",
                &Resource::new("profile", profile_name, record.owner_agent_id.as_deref()),
            )?;
        }
        self.sessions
            .create_with_owner(profile, ephemeral, mode, Some(&agent.agent_id))
    }

    fn require_session(
        &mut self,
        token: Option<&str>,
        session_id: &str,
    ) -> Result<SessionRecord, LensError> {
        let agent = self.authenticate(token)?;
        let record = self.sessions.get(session_id)?;
        let mut resource = Resource::new("session", session_id, record.owner_agent_id.as_deref());
        if let Some(profile) = &record.profile {
            resource = resource.with_profile(profile);
        }
        self.policy
            .require(Some(&agent.agent_id), "session.control", &resource)?;
        Ok(record)
    }

    pub fn start_session(
        &mut self,
        token: Option<&str>,
        session_id: &str,
        mode: Option<&str>,
    ) -> Result<Value, LensError> {
        self.require_session(token, session_id)?;
        self.sessions.start(session_id, mode)
    }

    pub fn stop_session(
        &mut self,
        token: Option<&str>,
        session_id: &str,
        save_state: Option<Value>,
    ) -> Result<Value, LensError> {
        self.require_session(token, session_id)?;
        self.sessions.stop(session_id, save_state)
    }

    pub fn save_session_state(
        &mut self,
        token: Option<&str>,
        session_id: &str,
        state: &Value,
    ) -> Result<Value, LensError> {
        self.require_session(token, session_id)?;
        self.sessions.save_state(session_id, state)
    }

    pub fn load_session_state(
        &mut self,
        token: Option<&str>,
        session_id: &str,
    ) -> Result<Option<Value>, LensError> {
        self.require_session(token, session_id)?;
        self.sessions.load_state(session_id)
    }

    pub fn delete_session(
        &mut self,
        token: Option<&str>,
        session_id: &str,
        confirm: bool,
    ) -> Result<Value, LensError> {
        self.require_session(token, session_id)?;
        self.sessions.delete(session_id, confirm)
    }
}
