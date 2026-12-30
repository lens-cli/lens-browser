export const EXIT = {
  OK: 0,
  FAILURE: 1,
  USAGE: 2,
  UNSUPPORTED: 3,
  TIMEOUT: 4,
};

export class LensError extends Error {
  constructor(code, message, exitCode = EXIT.FAILURE, details = undefined) {
    super(message);
    this.name = 'LensError';
    this.code = code;
    this.exitCode = exitCode;
    this.details = details;
  }
}
