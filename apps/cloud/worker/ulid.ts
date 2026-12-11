const ENCODING = "0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const ULID_RE = /^[0-7][0-9A-HJKMNP-TV-Z]{25}$/;
const HEX64_RE = /^[0-9a-f]{64}$/;

export function isValidUlid(value: string): boolean {
  return ULID_RE.test(value);
}

export function isValidDigest(value: string): boolean {
  return HEX64_RE.test(value);
}

let lastTime = -1;
let lastRand = new Uint8Array(10);

export function newUlid(nowMs?: number): string {
  const inputMs = nowMs === undefined ? Date.now() : nowMs;
  if (!Number.isFinite(inputMs) || inputMs < 0 || inputMs > 0xffffffffffff) {
    throw new RangeError("ULID timestamp out of 48-bit range");
  }
  let ms = Math.floor(inputMs);
  const bytes = new Uint8Array(10);
  if (nowMs === undefined && ms <= lastTime) {
    ms = lastTime;
    bytes.set(lastRand);
    // Increment 80-bit big-endian random counter by 1.
    let carry = 1;
    for (let i = 9; i >= 0 && carry; i--) {
      const sum = bytes[i]! + carry;
      bytes[i] = sum & 0xff;
      carry = sum >>> 8;
    }
    if (carry) {
      ms += 1;
      crypto.getRandomValues(bytes);
    }
  } else {
    crypto.getRandomValues(bytes);
  }
  if (nowMs === undefined) {
    lastTime = ms;
    lastRand = bytes.slice();
  }

  let time = ms;
  const timeChars = new Array<string>(10);
  for (let i = 9; i >= 0; i--) {
    timeChars[i] = ENCODING[time % 32]!;
    time = Math.floor(time / 32);
  }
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
