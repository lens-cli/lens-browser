import { EXIT, LensError } from './errors.js';

function parseUrl(input) {
  try {
    return new URL(input);
  } catch {
    throw new LensError('invalid_url', `Invalid URL: ${input}`, EXIT.USAGE);
  }
}

export function canonicalOrigin(input) {
  const url = parseUrl(input);
  if (url.protocol !== 'https:' && url.protocol !== 'http:') {
    throw new LensError('invalid_url', `Unsupported URL protocol: ${url.protocol}`, EXIT.USAGE);
  }
  if (url.username || url.password) {
    throw new LensError('invalid_url', 'URLs with embedded credentials are not allowed here.', EXIT.USAGE);
  }
  const defaultPort = url.protocol === 'https:' ? '443' : '80';
  const port = url.port && url.port !== defaultPort ? `:${url.port}` : '';
  return `${url.protocol}//${url.hostname.toLowerCase()}${port}`;
}

function assertHttpsVerificationUrl(url, expectedCanonical) {
  const parsed = parseUrl(url);
  if (parsed.protocol !== 'https:') {
    throw new LensError('untrusted_verification_link', 'Verification links must use HTTPS.', EXIT.FAILURE, {
      reason: 'not_https',
      url,
    });
  }
  const canonical = canonicalOrigin(url);
  const expectedParsed = new URL(expectedCanonical);
  const host = parsed.hostname.toLowerCase();
  const expectedHost = expectedParsed.hostname.toLowerCase();
  if (host.startsWith('xn--') && host !== expectedHost) {
    throw new LensError('untrusted_verification_link', 'Verification link uses a punycode host that does not match the expected origin.', EXIT.FAILURE, {
      reason: 'punycode_lookalike',
      url,
      host,
      expectedOrigin: expectedCanonical,
    });
  }
  if (canonical !== expectedCanonical) {
    throw new LensError('untrusted_verification_link', 'Verification link origin does not match the expected signup origin.', EXIT.FAILURE, {
      reason: 'origin_mismatch',
      url,
      origin: canonical,
      expectedOrigin: expectedCanonical,
    });
  }
  return parsed;
}

async function defaultFollowRedirect(url) {
  const response = await fetch(url, { method: 'HEAD', redirect: 'manual' });
  if (response.status >= 300 && response.status < 400) {
    const location = response.headers.get('location');
    return location ? new URL(location, url).href : null;
  }
  return null;
}

export async function validateVerificationLink(linkUrl, expectedOrigin, { followRedirect = defaultFollowRedirect, maxHops = 5 } = {}) {
  const expectedCanonical = canonicalOrigin(expectedOrigin);
  if (new URL(expectedOrigin).protocol !== 'https:') {
    throw new LensError('invalid_url', 'Expected signup origin must be HTTPS for verification links.', EXIT.USAGE);
  }
  let current = parseUrl(linkUrl).href;
  const hops = [];
  for (let hop = 0; hop <= maxHops; hop += 1) {
    assertHttpsVerificationUrl(current, expectedCanonical);
    hops.push(current);
    const next = await followRedirect(current);
    if (!next) {
      return { ok: true, url: current, origin: expectedCanonical, hops };
    }
    current = new URL(next, current).href;
  }
  throw new LensError('untrusted_verification_link', 'Verification link exceeded the redirect hop limit.', EXIT.FAILURE, {
    reason: 'too_many_redirects',
    url: current,
    expectedOrigin: expectedCanonical,
    hops,
  });
}

export function assertCodeSubmissionOrigin(pageUrl, expectedOrigin) {
  const expectedCanonical = canonicalOrigin(expectedOrigin);
  const actualCanonical = canonicalOrigin(pageUrl);
  if (actualCanonical !== expectedCanonical) {
    throw new LensError('untrusted_code_submission', 'Verification codes may only be submitted to the expected signup origin.', EXIT.FAILURE, {
      pageOrigin: actualCanonical,
      expectedOrigin: expectedCanonical,
    });
  }
  return actualCanonical;
}
