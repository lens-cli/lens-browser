import { EXIT, LensError } from './errors.js';

const PROFILE_NAME_RE = /^[A-Za-z0-9][A-Za-z0-9._-]*$/;
const SESSION_ID_RE = /^s_[a-f0-9]{12}$/;
const WINDOWS_RESERVED_RE = /^(con|prn|aux|nul|com[1-9]|lpt[1-9])$/i;

export function validateProfileName(name) {
  if (typeof name !== 'string' || name.length === 0) {
    throw new LensError('invalid_profile_name', 'Profile name is required.', EXIT.USAGE);
  }
  if (name.length > 64) {
    throw new LensError('invalid_profile_name', 'Profile name must be at most 64 characters.', EXIT.USAGE);
  }
  if (!PROFILE_NAME_RE.test(name) || name.endsWith('.')) {
    throw new LensError(
      'invalid_profile_name',
      'Profile name must be a single path component: letters, digits, ".", "_", "-", starting with a letter or digit, no trailing dot.',
      EXIT.USAGE,
    );
  }
  if (WINDOWS_RESERVED_RE.test(name)) {
    throw new LensError('invalid_profile_name', `Profile name "${name}" is reserved on Windows.`, EXIT.USAGE);
  }
  return name;
}

export function validateSessionId(id) {
  if (typeof id !== 'string' || !SESSION_ID_RE.test(id)) {
    throw new LensError('invalid_session_id', 'Invalid session id.', EXIT.USAGE);
  }
  return id;
}

export function profileKey(name) {
  return name.toLowerCase();
}
