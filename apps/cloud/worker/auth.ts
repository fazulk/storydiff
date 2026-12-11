import { constantTimeEqual, decryptText, encryptText, randomToken, sha256Hex } from "./crypto.ts";
import { apiBaseOf } from "./github.ts";
import { HttpError } from "./r2.ts";
import type { CloudEnv, SessionUser } from "./types.ts";

const SESSION_COOKIE = "storydiff_session";
const STATE_COOKIE = "storydiff_oauth_state";
const SESSION_TTL_SECONDS = 14 * 24 * 60 * 60;

export function parseCookies(header: string | null): Map<string, string> {
  const map = new Map<string, string>();
  if (!header) return map;
  for (const part of header.split(";")) {
    const eq = part.indexOf("=");
    if (eq <= 0) continue;
    const key = part.slice(0, eq).trim();
    const val = part.slice(eq + 1).trim();
    try {
      map.set(key, decodeURIComponent(val));
    } catch {
      map.set(key, val);
    }
  }
  return map;
}

function cookieFlags(request: Request, maxAge: number): string {
  const secure = new URL(request.url).protocol === "https:" ? "; Secure" : "";
  return `Path=/; HttpOnly; SameSite=Lax; Max-Age=${maxAge}${secure}`;
}

export function sanitizeNextPath(raw: string | null): string {
  if (!raw) return "/";
  // Only allow safe relative paths starting with a single slash and no control chars.
  if (!/^\/(?![/\\])[^\r\n\t]*$/.test(raw) || raw.includes("\\")) return "/";
  return raw;
}

export function isOAuthConfigured(env: CloudEnv): boolean {
  return Boolean(env.GITHUB_APP_CLIENT_ID && env.GITHUB_APP_CLIENT_SECRET && env.SESSION_SECRET);
}

export async function startGithubOAuth(request: Request, env: CloudEnv): Promise<Response> {
  if (!isOAuthConfigured(env)) {
    throw new HttpError(503, "GitHub OAuth is not configured on this deployment");
  }
  const url = new URL(request.url);
  const next = sanitizeNextPath(url.searchParams.get("next"));
  const nonce = randomToken("", 16);
  const statePayload = JSON.stringify({ nonce, next });
  const encodedState = btoa(statePayload);
  const callbackOrigin = (env.PUBLIC_URL || url.origin).replace(/\/+$/, "");

  const authorize = new URL("https://github.com/login/oauth/authorize");
  authorize.searchParams.set("client_id", env.GITHUB_APP_CLIENT_ID!);
  authorize.searchParams.set("redirect_uri", `${callbackOrigin}/auth/github/callback`);
  authorize.searchParams.set("state", nonce);

  const headers = new Headers();
  headers.set("Location", authorize.toString());
  headers.set("Cache-Control", "no-store");
  headers.append(
    "Set-Cookie",
    `${STATE_COOKIE}=${encodeURIComponent(encodedState)}; ${cookieFlags(request, 600)}`,
  );
  return new Response(null, { status: 302, headers });
}

export async function handleGithubOAuthCallback(request: Request, env: CloudEnv): Promise<Response> {
  if (!isOAuthConfigured(env)) {
    throw new HttpError(503, "GitHub OAuth is not configured on this deployment");
  }
  const url = new URL(request.url);
  const code = url.searchParams.get("code") ?? "";
  const stateParam = url.searchParams.get("state") ?? "";
  const setupAction = url.searchParams.get("setup_action");
  const cookies = parseCookies(request.headers.get("cookie"));
  const rawStateCookie = cookies.get(STATE_COOKIE);

  // Returning from GitHub App installation flow (no OAuth CSRF state cookie was issued by /auth/github).
  if (setupAction && !stateParam) {
    return new Response(null, {
      status: 302,
      headers: {
        Location: "/connect?installed=1",
        "Cache-Control": "no-store",
      },
    });
  }

  if (!code || !stateParam || !rawStateCookie) {
    throw new HttpError(400, "missing OAuth code or state cookie");
  }

  let parsedState: { nonce?: string; next?: string };
  try {
    parsedState = JSON.parse(atob(rawStateCookie));
  } catch {
    throw new HttpError(400, "invalid OAuth state cookie");
  }
  if (!parsedState.nonce || !(await constantTimeEqual(stateParam, parsedState.nonce))) {
    throw new HttpError(403, "OAuth state mismatch");
  }

  const callbackOrigin = (env.PUBLIC_URL || url.origin).replace(/\/+$/, "");
  const tokenRes = await fetch("https://github.com/login/oauth/access_token", {
    method: "POST",
    headers: {
      Accept: "application/json",
      "Content-Type": "application/json",
      "User-Agent": "storydiff-cloud/0.3.0",
    },
    redirect: "manual",
    body: JSON.stringify({
      client_id: env.GITHUB_APP_CLIENT_ID!,
      client_secret: env.GITHUB_APP_CLIENT_SECRET!,
      code,
      redirect_uri: `${callbackOrigin}/auth/github/callback`,
    }),
  });
  if (!tokenRes.ok) {
    throw new HttpError(502, `GitHub OAuth token exchange failed (${tokenRes.status})`);
  }
  const tokenJson = (await tokenRes.json()) as { access_token?: string; error_description?: string };
  if (!tokenJson.access_token) {
    throw new HttpError(401, tokenJson.error_description || "GitHub OAuth returned no access token");
  }

  const userRes = await fetch(`${apiBaseOf(env)}/user`, {
    headers: {
      Accept: "application/vnd.github+json",
      Authorization: `Bearer ${tokenJson.access_token}`,
      "User-Agent": "storydiff-cloud/0.3.0",
    },
    redirect: "manual",
  });
  if (!userRes.ok) {
    throw new HttpError(502, `GitHub /user lookup failed (${userRes.status})`);
  }
  const ghUser = (await userRes.json()) as {
    id: number;
    login: string;
    name?: string | null;
    avatar_url?: string | null;
  };

  const nowIso = new Date().toISOString();
  await env.DB.prepare(
    `INSERT INTO users (github_id, login, name, avatar_url, updated_at)
     VALUES (?, ?, ?, ?, ?)
     ON CONFLICT(github_id) DO UPDATE SET
       login = excluded.login,
       name = excluded.name,
       avatar_url = excluded.avatar_url,
       updated_at = excluded.updated_at`,
  )
    .bind(ghUser.id, ghUser.login, ghUser.name ?? null, ghUser.avatar_url ?? null, nowIso)
    .run();

  const rawSession = randomToken("sd_sess_", 24);
  const idHash = await sha256Hex(rawSession);
  const encToken = await encryptText(env.SESSION_SECRET!, tokenJson.access_token);
  const expiresAt = Math.floor(Date.now() / 1000) + SESSION_TTL_SECONDS;

  await env.DB.prepare(
    "INSERT INTO sessions (id_hash, user_id, gh_token_enc, expires_at, created_at) VALUES (?, ?, ?, ?, ?)",
  )
    .bind(idHash, ghUser.id, encToken, expiresAt, nowIso)
    .run();

  const headers = new Headers();
  headers.set("Location", sanitizeNextPath(parsedState.next ?? "/"));
  headers.set("Cache-Control", "no-store");
  headers.append("Set-Cookie", `${STATE_COOKIE}=; ${cookieFlags(request, 0)}`);
  headers.append(
    "Set-Cookie",
    `${SESSION_COOKIE}=${encodeURIComponent(rawSession)}; ${cookieFlags(request, SESSION_TTL_SECONDS)}`,
  );
  return new Response(null, { status: 302, headers });
}

export async function getSessionUser(request: Request, env: CloudEnv): Promise<SessionUser | null> {
  if (!env.SESSION_SECRET) return null;
  const raw = parseCookies(request.headers.get("cookie")).get(SESSION_COOKIE);
  if (!raw) return null;
  const idHash = await sha256Hex(raw);
  const nowSec = Math.floor(Date.now() / 1000);
  const row = await env.DB.prepare(
    `SELECT s.gh_token_enc, s.expires_at, u.github_id, u.login, u.name, u.avatar_url
     FROM sessions s
     JOIN users u ON u.github_id = s.user_id
     WHERE s.id_hash = ? AND s.expires_at > ?`,
  )
    .bind(idHash, nowSec)
    .first<{
      gh_token_enc: string;
      expires_at: number;
      github_id: number;
      login: string;
      name: string | null;
      avatar_url: string | null;
    }>();
  if (!row) return null;
  try {
    const gh_token = await decryptText(env.SESSION_SECRET, row.gh_token_enc);
    return {
      github_id: row.github_id,
      login: row.login,
      name: row.name,
      avatar_url: row.avatar_url,
      gh_token,
    };
  } catch {
    return null;
  }
}

export async function logoutSession(request: Request, env: CloudEnv): Promise<Response> {
  const raw = parseCookies(request.headers.get("cookie")).get(SESSION_COOKIE);
  if (raw) {
    const idHash = await sha256Hex(raw);
    await env.DB.prepare("DELETE FROM sessions WHERE id_hash = ?").bind(idHash).run();
  }
  const headers = new Headers();
  headers.set("Content-Type", "application/json; charset=utf-8");
  headers.set("Cache-Control", "no-store");
  headers.append("Set-Cookie", `${SESSION_COOKIE}=; ${cookieFlags(request, 0)}`);
  return new Response(JSON.stringify({ ok: true }), { status: 200, headers });
}
