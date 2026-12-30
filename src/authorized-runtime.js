import { AgentIdentityStore } from './identity.js';
import { AuthorizationPolicy } from './authorization.js';
import { exportProfileBundle } from './profile-archive.js';
import { ProfileStore } from './profile-store.js';
import { SessionStore } from './session-store.js';

export class AuthorizedRuntime {
  constructor({
    identities = new AgentIdentityStore(),
    policy = new AuthorizationPolicy(),
    profiles = new ProfileStore(),
    sessions = null,
  } = {}) {
    this.identities = identities;
    this.policy = policy;
    this.profiles = profiles;
    this.sessions = sessions ?? new SessionStore({ profiles });
  }

  issueAgent(label) {
    return this.identities.issue({ label });
  }

  async authenticate(token) {
    return this.identities.requireToken(token);
  }

  async createProfile(token, name) {
    const agent = await this.authenticate(token);
    this.policy.require(agent.agentId, 'profile.create', { type: 'profile', id: name, ownerAgentId: agent.agentId });
    return this.profiles.create(name, { ownerAgentId: agent.agentId });
  }

  async selectProfile(token, name) {
    const agent = await this.authenticate(token);
    const profile = await this.profiles.get(name);
    this.policy.require(agent.agentId, 'profile.select', {
      type: 'profile',
      id: name,
      ownerAgentId: profile.ownerAgentId,
    });
    return profile;
  }

  async deleteProfile(token, name, options = {}) {
    const agent = await this.authenticate(token);
    const profile = await this.profiles.get(name);
    this.policy.require(agent.agentId, 'profile.delete', {
      type: 'profile',
      id: name,
      ownerAgentId: profile.ownerAgentId,
    });
    return this.profiles.delete(name, options);
  }

  async exportProfile(token, name, options = {}) {
    const agent = await this.authenticate(token);
    const profile = await this.profiles.get(name);
    this.policy.require(agent.agentId, 'profile.export', {
      type: 'profile',
      id: name,
      ownerAgentId: profile.ownerAgentId,
    });
    return exportProfileBundle(this.profiles, name, options);
  }

  async createSession(token, { profile = null, ephemeral = false, mode = 'headless' } = {}) {
    const agent = await this.authenticate(token);
    if (profile) {
      const record = await this.profiles.get(profile);
      this.policy.require(agent.agentId, 'session.control', {
        type: 'profile',
        id: profile,
        ownerAgentId: record.ownerAgentId,
      });
    }
    return this.sessions.create({ profile, ephemeral, mode, ownerAgentId: agent.agentId });
  }

  async #requireSession(token, sessionId, action = 'session.control') {
    const agent = await this.authenticate(token);
    const record = await this.sessions.get(sessionId);
    this.policy.require(agent.agentId, action, {
      type: 'session',
      id: sessionId,
      ownerAgentId: record.ownerAgentId,
      profileId: record.profile,
    });
    return { agent, record };
  }

  async startSession(token, sessionId, options = {}) {
    await this.#requireSession(token, sessionId);
    return this.sessions.start(sessionId, options);
  }

  async stopSession(token, sessionId, options = {}) {
    await this.#requireSession(token, sessionId);
    return this.sessions.stop(sessionId, options);
  }

  async saveSessionState(token, sessionId, state) {
    await this.#requireSession(token, sessionId);
    return this.sessions.saveState(sessionId, state);
  }

  async loadSessionState(token, sessionId) {
    await this.#requireSession(token, sessionId);
    return this.sessions.loadState(sessionId);
  }

  async deleteSession(token, sessionId, options = {}) {
    await this.#requireSession(token, sessionId);
    return this.sessions.delete(sessionId, options);
  }
}
