import crypto from 'node:crypto';
import { EXIT, LensError } from './errors.js';

export const ACTIONS = Object.freeze([
  'profile.select',
  'profile.create',
  'profile.delete',
  'profile.export',
  'session.control',
  'vault.read',
  'vault.write',
  'mailbox.read',
  'mailbox.pair',
  'handoff',
  'plugin.load',
]);

const ACTION_SET = new Set(ACTIONS);

export class AuthorizationPolicy {
  constructor({ now = () => Date.now() } = {}) {
    this.grants = new Map();
    this.decisions = [];
    this.now = now;
  }

  grant({ agentId, action, resourceType, resourceId, grantedBy = 'operator', ttlMs = null } = {}) {
    if (!agentId) throw new LensError('invalid_grant', 'Grant requires an agentId.', EXIT.USAGE);
    if (!ACTION_SET.has(action)) throw new LensError('invalid_grant', `Unknown action: ${action}`, EXIT.USAGE);
    if (!resourceType || !resourceId) {
      throw new LensError('invalid_grant', 'Grant requires resourceType and resourceId.', EXIT.USAGE);
    }
    const id = `gr_${crypto.randomBytes(8).toString('hex')}`;
    const createdAt = new Date(this.now()).toISOString();
    const grant = {
      id,
      agentId,
      action,
      resourceType,
      resourceId,
      grantedBy,
      createdAt,
      expiresAt: ttlMs ? new Date(this.now() + ttlMs).toISOString() : null,
      revokedAt: null,
    };
    this.grants.set(id, grant);
    return { ...grant };
  }

  revoke(grantId) {
    const grant = this.grants.get(grantId);
    if (!grant) throw new LensError('grant_not_found', `Grant "${grantId}" not found.`, EXIT.FAILURE);
    grant.revokedAt = new Date(this.now()).toISOString();
    return { ...grant };
  }

  #grantActive(grant) {
    if (grant.revokedAt) return false;
    if (grant.expiresAt && Date.parse(grant.expiresAt) <= this.now()) return false;
    return true;
  }

  authorize({ agentId, action, resource } = {}) {
    const now = this.now();
    const decision = {
      agentId: agentId ?? null,
      action: action ?? null,
      resourceType: resource?.type ?? null,
      resourceId: resource?.id ?? null,
      allowed: false,
      reason: 'no_grant',
      timestamp: new Date(now).toISOString(),
    };
    if (!agentId) {
      decision.reason = 'missing_identity';
      this.decisions.push(decision);
      return decision;
    }
    if (!ACTION_SET.has(action)) {
      decision.reason = 'unknown_action';
      this.decisions.push(decision);
      return decision;
    }
    if (!resource || !resource.type || !resource.id) {
      decision.reason = 'invalid_resource';
      this.decisions.push(decision);
      return decision;
    }
    if (resource.ownerAgentId && resource.ownerAgentId === agentId) {
      decision.allowed = true;
      decision.reason = 'owner';
      this.decisions.push(decision);
      return decision;
    }
    const resourceKeys = [{ type: resource.type, id: resource.id }];
    if (resource.type === 'session' && resource.profileId) {
      resourceKeys.push({ type: 'profile', id: resource.profileId });
    }
    for (const grant of this.grants.values()) {
      if (!this.#grantActive(grant)) continue;
      if (grant.agentId !== agentId) continue;
      if (grant.action !== action) continue;
      if (!resourceKeys.some((key) => key.type === grant.resourceType && key.id === grant.resourceId)) continue;
      decision.allowed = true;
      decision.reason = 'grant';
      decision.grantId = grant.id;
      this.decisions.push(decision);
      return decision;
    }
    decision.reason = 'no_grant';
    this.decisions.push(decision);
    return decision;
  }

  require(agentId, action, resource) {
    const decision = this.authorize({ agentId, action, resource });
    if (!decision.allowed) {
      throw new LensError(
        'unauthorized',
        `Agent is not authorized for ${action} on ${resource?.type ?? 'resource'} "${resource?.id ?? 'unknown'}".`,
        EXIT.FAILURE,
        { action, resourceType: resource?.type, resourceId: resource?.id, reason: decision.reason },
      );
    }
    return decision;
  }
}
