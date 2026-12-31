import { execFile } from 'node:child_process';
import fsp from 'node:fs/promises';
import path from 'node:path';
import { promisify } from 'node:util';
import { EXIT, LensError } from './errors.js';
import { writeJsonAtomic } from './fs-utils.js';
import { assertCodeSubmissionOrigin, canonicalOrigin, validateVerificationLink } from './origins.js';
import { ProfileStore } from './profile-store.js';

const execFileAsync = promisify(execFile);
const DEFAULT_TIMEOUT_MS = 30000;
const URL_RE = /https?:\/\/[^\s<>"')\]]+/gi;
const CODE_RE = /\b(\d{6})\b/;

function extractUrls(text) {
  return [...String(text ?? '').matchAll(URL_RE)].map((match) => match[0].replace(/[.,;]+$/, ''));
}

function extractCodeFromText(text) {
  const match = String(text ?? '').match(CODE_RE);
  return match ? match[1] : null;
}

function normalizeMessage(raw, fallbackId) {
  return {
    id: raw?.id ?? raw?.messageId ?? fallbackId,
    from: raw?.from ?? '',
    subject: raw?.subject ?? '',
    text: raw?.text ?? raw?.body ?? raw?.snippet ?? '',
    links: Array.isArray(raw?.links) ? raw.links : extractUrls(raw?.text ?? raw?.body ?? ''),
  };
}

function flattenMessageList(parsed) {
  if (Array.isArray(parsed)) return parsed;
  if (Array.isArray(parsed?.messages)) return parsed.messages;
  if (Array.isArray(parsed?.data)) return parsed.data;
  if (parsed?.message) return [parsed.message];
  if (parsed?.id || parsed?.text || parsed?.body) return [parsed];
  return [];
}

export class LensMailCliProvider {
  constructor({ runner = null, profile = null, prefix = 'agent', ttl = '15m', address = null, pollIntervalMs = 150 } = {}) {
    this.name = 'lens-mail';
    this.profile = profile;
    this.prefix = prefix;
    this.ttl = ttl;
    this.address = address;
    this.pollIntervalMs = pollIntervalMs;
    this.runner = runner ?? this.#defaultRunner.bind(this);
    this.lastState = { checkedAt: null, messageCount: 0 };
  }

  async #defaultRunner(args) {
    const base = ['--json'];
    const fullArgs = this.profile ? [...base, '--as', this.profile, ...args] : [...base, ...args];
    const { stdout } = await execFileAsync('lens-mail', fullArgs, { timeout: 40000 });
    return stdout;
  }

  async provision() {
    if (this.address) return this.address;
    const raw = await this.runner(['temp', '--name', this.prefix, '--ttl', this.ttl]);
    const parsed = typeof raw === 'string' ? JSON.parse(raw) : raw;
    const address = parsed?.address ?? parsed?.mailbox ?? parsed?.data?.address ?? null;
    if (!address) throw new LensError('mailbox_provision_failed', 'Lens Mail did not return a mailbox address.', EXIT.FAILURE);
    this.address = address;
    return address;
  }

  async listMessages() {
    const raw = await this.runner(['check', '--unread']);
    const parsed = typeof raw === 'string' ? JSON.parse(raw) : raw;
    const messages = flattenMessageList(parsed).map((item, index) => normalizeMessage(item, `lens-mail-${index}`));
    this.lastState = { checkedAt: new Date().toISOString(), messageCount: messages.length };
    return messages;
  }

  async waitForMessage({ from = null, subject = null, timeoutMs = DEFAULT_TIMEOUT_MS } = {}) {
    const args = ['wait'];
    if (from) args.push('--from', from);
    if (subject) args.push('--subject', subject);
    args.push('--timeout', String(Math.max(1, Math.ceil(timeoutMs / 1000))));
    const raw = await this.runner(args);
    const parsed = typeof raw === 'string' ? JSON.parse(raw) : raw;
    const list = flattenMessageList(parsed);
    if (list.length === 0) {
      throw new LensError('mailbox_timeout', 'No verification message arrived before the timeout.', EXIT.TIMEOUT, {
        provider: this.name,
        address: this.address,
        state: this.lastState,
      });
    }
    const message = normalizeMessage(list[0], 'lens-mail-message');
    this.lastState = { checkedAt: new Date().toISOString(), messageCount: list.length };
    return message;
  }

  extractCode(message) {
    return message?.code ?? extractCodeFromText(message?.text);
  }
}

export class DirectoryMailboxProvider {
  constructor({ dir, address = 'forwarding@local', pollIntervalMs = 50 } = {}) {
    this.name = 'directory-forwarding';
    this.dir = dir;
    this.address = address;
    this.pollIntervalMs = pollIntervalMs;
    this.lastState = { checkedAt: null, messageCount: 0 };
  }

  async listMessages() {
    let entries = [];
    try {
      entries = (await fsp.readdir(this.dir)).filter((name) => name.endsWith('.json')).sort();
    } catch (err) {
      if (err.code !== 'ENOENT') throw err;
    }
    const messages = [];
    for (const entry of entries) {
      try {
        const raw = JSON.parse(await fsp.readFile(path.join(this.dir, entry), 'utf8'));
        messages.push(normalizeMessage(raw, entry));
      } catch {
        // ignore malformed drops; they are untrusted input
      }
    }
    this.lastState = { checkedAt: new Date().toISOString(), messageCount: messages.length };
    return messages;
  }

  async waitForMessage({ from = null, subject = null, timeoutMs = DEFAULT_TIMEOUT_MS } = {}) {
    const started = Date.now();
    while (true) {
      const messages = await this.listMessages();
      const matched = messages.find(
        (message) =>
          (!from || message.from.includes(from)) && (!subject || message.subject.toLowerCase().includes(subject.toLowerCase())),
      );
      if (matched) return matched;
      if (Date.now() - started >= timeoutMs) {
        throw new LensError('mailbox_timeout', 'No verification message arrived before the timeout.', EXIT.TIMEOUT, {
          provider: this.name,
          address: this.address,
          state: this.lastState,
        });
      }
      await new Promise((resolve) => setTimeout(resolve, Math.min(this.pollIntervalMs, Math.max(1, timeoutMs))));
    }
  }

  extractCode(message) {
    return message?.code ?? extractCodeFromText(message?.text);
  }
}

export class ManualMailboxProvider {
  constructor({ address = 'manual@handoff', fetchMessage } = {}) {
    this.name = 'manual-handoff';
    this.address = address;
    this.fetchMessage = fetchMessage;
    this.lastState = { checkedAt: null, messageCount: 0 };
  }

  async listMessages() {
    return [];
  }

  async waitForMessage({ timeoutMs = DEFAULT_TIMEOUT_MS } = {}) {
    if (typeof this.fetchMessage !== 'function') {
      throw new LensError('mailbox_timeout', 'Manual mailbox has no operator response handler.', EXIT.TIMEOUT, {
        provider: this.name,
        address: this.address,
        state: this.lastState,
      });
    }
    const result = await Promise.race([
      Promise.resolve().then(() => this.fetchMessage({ timeoutMs })),
      new Promise((_, reject) =>
        setTimeout(
          () =>
            reject(
              new LensError('mailbox_timeout', 'Manual handoff timed out waiting for the operator.', EXIT.TIMEOUT, {
                provider: this.name,
                address: this.address,
                state: this.lastState,
              }),
            ),
          timeoutMs,
        ),
      ),
    ]).catch((err) => {
      if (err instanceof LensError) throw err;
      throw new LensError('mailbox_timeout', `Manual handoff failed: ${err.message}`, EXIT.TIMEOUT, {
        provider: this.name,
        address: this.address,
        state: this.lastState,
      });
    });
    this.lastState = { checkedAt: new Date().toISOString(), messageCount: 1 };
    return normalizeMessage(result, 'manual-message');
  }

  extractCode(message) {
    return message?.code ?? extractCodeFromText(message?.text);
  }
}

export async function pairMailbox(store, profileName, provider, address = null) {
  const profile = await store.get(profileName);
  const resolvedAddress = address ?? provider.address ?? null;
  if (!resolvedAddress) {
    throw new LensError('invalid_mailbox', 'Mailbox pairing requires a provider address.', EXIT.USAGE);
  }
  profile.mailbox = { provider: provider.name, address: resolvedAddress };
  await writeJsonAtomic(store.fileFor(profileName), profile);
  return { profile: profileName, mailbox: profile.mailbox };
}

export function verificationCodeFromMessage(provider, message) {
  const code = provider.extractCode ? provider.extractCode(message) : extractCodeFromText(message.text);
  if (!code) {
    throw new LensError('verification_code_missing', 'No verification code was found in the message.', EXIT.FAILURE, {
      messageId: message?.id ?? null,
    });
  }
  return code;
}

export async function verificationLinkFromMessage(provider, message, expectedOrigin, options = {}) {
  const candidates = Array.isArray(message?.links) && message.links.length > 0 ? message.links : extractUrls(message?.text);
  if (candidates.length === 0) {
    throw new LensError('verification_link_missing', 'No link was found in the message.', EXIT.FAILURE, {
      messageId: message?.id ?? null,
    });
  }
  const failures = [];
  for (const candidate of candidates) {
    try {
      return await validateVerificationLink(candidate, expectedOrigin, options);
    } catch (err) {
      failures.push({ url: candidate, reason: err.details?.reason ?? err.code });
    }
  }
  throw new LensError('untrusted_verification_link', 'No verification link in the message passed origin validation.', EXIT.FAILURE, {
    failures,
    expectedOrigin: canonicalOrigin(expectedOrigin),
  });
}

export async function completeEmailVerification({
  provider,
  expectedOrigin,
  from = null,
  subject = null,
  timeoutMs = DEFAULT_TIMEOUT_MS,
  pageUrl,
  submit,
} = {}) {
  let message;
  try {
    message = await provider.waitForMessage({ from, subject, timeoutMs });
  } catch (err) {
    if (err instanceof LensError) throw err;
    throw new LensError('mailbox_timeout', `Mailbox wait failed: ${err.message}`, EXIT.TIMEOUT, {
      provider: provider.name,
      address: provider.address ?? null,
    });
  }
  const code = verificationCodeFromMessage(provider, message);
  const origin = assertCodeSubmissionOrigin(pageUrl, expectedOrigin);
  if (typeof submit === 'function') {
    await submit({ code, url: pageUrl, origin, message });
  }
  return { messageId: message.id, code, origin };
}

export { extractUrls, extractCodeFromText };
