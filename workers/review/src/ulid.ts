const ENCODING = "0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const ULID_RE = /^[0-7][0-9A-HJKMNP-TV-Z]{25}$/;
const HEX64_RE = /^[0-9a-f]{64}$/;

export function isValidUlid(value: string): boolean {
  return ULID_RE.test(value);
}

export function isValidDigest(value: string): boolean {
  return HEX64_RE.test(value);
}

/** Generates a 26-character Crockford Base32 ULID using Web Crypto randomness. */
export function newUlid(nowMs: number = Date.now()): string {
  if (!Number.isFinite(nowMs) || nowMs < 0 || nowMs > 0xffffffffffff) {
    throw new RangeError("ULID timestamp out of 48-bit range");
  }
  let time = Math.floor(nowMs);
  const timeChars = new Array<string>(10);
  for (let i = 9; i >= 0; i--) {
    timeChars[i] = ENCODING[time % 32]!;
    time = Math.floor(time / 32);
  }

  // 16 base32 chars = 80 bits = 10 random bytes.
  const bytes = new Uint8Array(10);
  crypto.getRandomValues(bytes);
  const randChars = new Array<string>(16);
  let bitBuf = 0;
  let bits = 0;
  let out = 0;
  for (let i = 0; i < bytes.length; i++) {
    bitBuf = (bitBuf << 8) | bytes[i]!;
    bits += 8;
    while (bits >= 5) {
      bits -= 5;
      randChars[out++] = ENCODING[(bitBuf >>> bits) & 31]!;
    }
  }
  return timeChars.join("") + randChars.join("");
}
