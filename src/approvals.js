import crypto from 'node:crypto';
import { EXIT, LensError } from './errors.js';

const HOST_CHANNELS = new Set(['host_cli', 'host_dashboard', 'operator_tty']);
const DEFAULT_TTL_MS = 60_000;

function normalizeAction(action) {
  if (typeof action !== 'string' || action.trim().length === 0) {
    throw new LensError('invalid_approval', 'Approval action is required.', EXIT.USAGE);
  }
  return action.trim().toLowerCase().replace(/\s+/g, ' ');
}

function normalizeOrigin(origin) {
  let url;
  try {
    url = new URL(origin);
  } catch {
    throw new LensError('invalid_approval', `Invalid origin: ${origin}`, EXIT.USAGE);
  }
  if (url.protocol !== 'https:' && url.protocol !== 'http:') {
    throw new LensError('invalid_approval', 'Origin must be http(s).', EXIT.USAGE);
  }
  const defaultPort = url.protocol === 'https:' ? '443' : '80';
  const port = url.port && url.port !== defaultPort ? `:${url.port}` : '';
  return `${url.protocol}//${url.hostname.toLowerCase()}${port}`;
}

function normalizeText(value, field) {
  if (typeof value !== 'string' || value.trim().length === 0) {
    throw new LensError('invalid_approval', `Approval ${field} is required.`, EXIT.USAGE);
  }
  return value.trim();
}

function normalizeDescriptor({ action, origin, sessionId, resource = null }) {
  return {
    action: normalizeAction(action),
    origin: normalizeOrigin(origin),
    sessionId: normalizeText(sessionId, 'sessionId'),
    resource: resource === null ? null : normalizeText(String(resource), 'resource'),
  };
}

export class ApprovalManager {
  constructor({ ttlMs = DEFAULT_TTL_MS, maxTtlMs = DEFAULT_TTL_MS, now = () => Date.now() } = {}) {
    this.ttlMs = Math.min(ttlMs, maxTtlMs);
    this.maxTtlMs = maxTtlMs;
    this.now = now;
    this.tokens = new Map();
    this.decisions = [];
  }

  issue({ hostChannel, action, origin, sessionId, resource = null, ttlMs } = {}) {
    if (!HOST_CHANNELS.has(hostChannel)) {
      throw new LensError(
        'approval_source_forbidden',
        'Approval tokens may only be minted by a host-mediated operator channel.',
        EXIT.FAILURE,
      );
    }
    const descriptor = normalizeDescriptor({ action, origin, sessionId, resource });
    const ttl = Math.min(ttlMs ?? this.ttlMs, this.maxTtlMs);
    const token = `apr_${crypto.randomBytes(24).toString('hex')}`;
    const now = this.now();
    const record = {
      token,
      ...descriptor,
      issuedAt: new Date(now).toISOString(),
      expiresAt: new Date(now + ttl).toISOString(),
      usedAt: null,
    };
    this.tokens.set(token, record);
    return {
      token,
      ...descriptor,
      issuedAt: record.issuedAt,
      expiresAt: record.expiresAt,
    };
  }

  verify({ token, action, origin, sessionId, resource = null } = {}) {
    const decide = (allowed, reason, extra = {}) => {
      const decision = {
        allowed,
        reason,
        action: typeof action === 'string' ? action : null,
        sessionId: typeof sessionId === 'string' ? sessionId : null,
        timestamp: new Date(this.now()).toISOString(),
        ...extra,
      };
      this.decisions.push(decision);
      return decision;
    };
    if (typeof token !== 'string' || !token.startsWith('apr_')) return decide(false, 'invalid_token');
    const record = this.tokens.get(token);
    if (!record) return decide(false, 'unknown_token');
    if (record.usedAt) return decide(false, 'already_used');
    if (Date.parse(record.expiresAt) <= this.now()) return decide(false, 'expired');
    let presented;
    try {
      presented = normalizeDescriptor({ action, origin, sessionId, resource });
    } catch {
      return decide(false, 'invalid_descriptor');
    }
    if (
      presented.action !== record.action ||
      presented.origin !== record.origin ||
      presented.sessionId !== record.sessionId ||
      presented.resource !== record.resource
    ) {
      return decide(false, 'descriptor_mismatch');
    }
    record.usedAt = new Date(this.now()).toISOString();
    return decide(true, 'approved');
  }
}
