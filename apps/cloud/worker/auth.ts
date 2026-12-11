import { constantTimeEqual, decryptText, encryptText, randomToken, sha256Hex } from "./crypto.ts";
import { apiBaseOf } from "./github.ts";
import { HttpError } from "./r2.ts";
import type { CloudEnv, SessionUser } from "./types.ts";

const SESSION_COOKIE = "storydiff_session";
const STATE_COOKIE = "storydiff_oauth_state";
const SESSION_TTL_SECONDS = 14 * 24 * 60 * 60;
const REFRESH_LEEWAY_SECONDS = 300;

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

function oauthOriginOf(env: CloudEnv): string {
  // Allows tests to mock GitHub OAuth endpoints via GITHUB_API_URL when running locally.
  if (env.GITHUB_API_URL && !env.GITHUB_API_URL.startsWith("https://api.github.com")) {
    return env.GITHUB_API_URL.replace(/\/+$/, "");
  }
  return "https://github.com";
}

export async function handleGithubOAuthCallback(request: Request, env: CloudEnv): Promise<Response> {
  if (!isOAuthConfigured(env)) {
    throw new HttpError(503, "GitHub OAuth is not configured on this deployment");
  }
  const url = new URL(request.url);
  const code = url.searchParams.get("code") ?? "";
  const stateParam = url.searchParams.get("state") ?? "";
  const setupAction = url.searchParams.get("setup_action");
  const installationIdParam = url.searchParams.get("installation_id");
  const cookies = parseCookies(request.headers.get("cookie"));
  const rawStateCookie = cookies.get(STATE_COOKIE);

  // Returning from GitHub App installation flow (no CSRF state cookie was issued by /auth/github).
  if ((setupAction || installationIdParam) && !stateParam) {
    const existing = await getSessionUser(request, env);
    const target = existing
      ? "/connect?installed=1"
      : "/auth/github?next=%2Fconnect%3Finstalled%3D1";
    return new Response(null, {
      status: 302,
      headers: {
        Location: target,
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
  const tokenRes = await fetch(`${oauthOriginOf(env)}/login/oauth/access_token`, {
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
  const tokenJson = (await tokenRes.json()) as {
    access_token?: string;
    expires_in?: number;
    refresh_token?: string;
    refresh_token_expires_in?: number;
    error_description?: string;
  };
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

  const nowSec = Math.floor(Date.now() / 1000);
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
  const encRefresh = tokenJson.refresh_token
    ? await encryptText(env.SESSION_SECRET!, tokenJson.refresh_token)
    : null;
  const ghTokenExpiresAt =
    typeof tokenJson.expires_in === "number" && tokenJson.expires_in > 0
      ? nowSec + Math.floor(tokenJson.expires_in)
      : null;

  // Never keep a Storydiff session alive past an unrefreshable upstream GitHub token.
  let sessionTtl = SESSION_TTL_SECONDS;
  if (ghTokenExpiresAt !== null && !encRefresh) {
    sessionTtl = Math.min(sessionTtl, Math.max(60, ghTokenExpiresAt - nowSec));
  } else if (
    typeof tokenJson.refresh_token_expires_in === "number" &&
    tokenJson.refresh_token_expires_in > 0
  ) {
    sessionTtl = Math.min(sessionTtl, Math.floor(tokenJson.refresh_token_expires_in));
  }
  const expiresAt = nowSec + sessionTtl;

  await env.DB.prepare(
    `INSERT INTO sessions (
       id_hash, user_id, gh_token_enc, gh_refresh_enc, gh_token_expires_at, expires_at, created_at
     ) VALUES (?, ?, ?, ?, ?, ?, ?)`,
  )
    .bind(idHash, ghUser.id, encToken, encRefresh, ghTokenExpiresAt, expiresAt, nowIso)
    .run();

  const headers = new Headers();
  headers.set("Location", sanitizeNextPath(parsedState.next ?? "/"));
  headers.set("Cache-Control", "no-store");
  headers.append("Set-Cookie", `${STATE_COOKIE}=; ${cookieFlags(request, 0)}`);
  headers.append(
    "Set-Cookie",
    `${SESSION_COOKIE}=${encodeURIComponent(rawSession)}; ${cookieFlags(request, sessionTtl)}`,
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
    `SELECT s.gh_token_enc, s.gh_refresh_enc, s.gh_token_expires_at, s.expires_at,
            u.github_id, u.login, u.name, u.avatar_url
     FROM sessions s
     JOIN users u ON u.github_id = s.user_id
     WHERE s.id_hash = ? AND s.expires_at > ?`,
  )
    .bind(idHash, nowSec)
    .first<{
      gh_token_enc: string;
      gh_refresh_enc: string | null;
      gh_token_expires_at: number | null;
      expires_at: number;
      github_id: number;
      login: string;
      name: string | null;
      avatar_url: string | null;
    }>();
  if (!row) return null;

  try {
    let ghToken = await decryptText(env.SESSION_SECRET, row.gh_token_enc);
    const needsRefresh =
      row.gh_token_expires_at !== null &&
      row.gh_token_expires_at <= nowSec + REFRESH_LEEWAY_SECONDS;

    if (needsRefresh) {
      if (
        !row.gh_refresh_enc ||
        !env.GITHUB_APP_CLIENT_ID ||
        !env.GITHUB_APP_CLIENT_SECRET
      ) {
        if (row.gh_token_expires_at !== null && row.gh_token_expires_at <= nowSec) {
          await env.DB.prepare("DELETE FROM sessions WHERE id_hash = ?").bind(idHash).run();
          return null;
        }
      } else {
        const refreshToken = await decryptText(env.SESSION_SECRET, row.gh_refresh_enc);
        const res = await fetch(`${oauthOriginOf(env)}/login/oauth/access_token`, {
          method: "POST",
          headers: {
            Accept: "application/json",
            "Content-Type": "application/json",
            "User-Agent": "storydiff-cloud/0.3.0",
          },
          redirect: "manual",
          body: JSON.stringify({
            client_id: env.GITHUB_APP_CLIENT_ID,
            client_secret: env.GITHUB_APP_CLIENT_SECRET,
            grant_type: "refresh_token",
            refresh_token: refreshToken,
          }),
        });
        if (!res.ok) {
          if (row.gh_token_expires_at! <= nowSec) {
            await env.DB.prepare("DELETE FROM sessions WHERE id_hash = ?").bind(idHash).run();
            return null;
          }
        } else {
          const refreshed = (await res.json()) as {
            access_token?: string;
            expires_in?: number;
            refresh_token?: string;
            refresh_token_expires_in?: number;
          };
          if (!refreshed.access_token) {
            await env.DB.prepare("DELETE FROM sessions WHERE id_hash = ?").bind(idHash).run();
            return null;
          }
          ghToken = refreshed.access_token;
          const nextEncToken = await encryptText(env.SESSION_SECRET, refreshed.access_token);
          const nextEncRefresh = refreshed.refresh_token
            ? await encryptText(env.SESSION_SECRET, refreshed.refresh_token)
            : row.gh_refresh_enc;
          const nextGhExp =
            typeof refreshed.expires_in === "number" && refreshed.expires_in > 0
              ? nowSec + Math.floor(refreshed.expires_in)
              : null;
          const nextSessExp =
            typeof refreshed.refresh_token_expires_in === "number" &&
            refreshed.refresh_token_expires_in > 0
              ? Math.min(nowSec + SESSION_TTL_SECONDS, nowSec + Math.floor(refreshed.refresh_token_expires_in))
              : row.expires_at;
          await env.DB.prepare(
            `UPDATE sessions
             SET gh_token_enc = ?, gh_refresh_enc = ?, gh_token_expires_at = ?, expires_at = ?
             WHERE id_hash = ?`,
          )
            .bind(nextEncToken, nextEncRefresh, nextGhExp, nextSessExp, idHash)
            .run();
        }
      }
    }

    return {
      github_id: row.github_id,
      login: row.login,
      name: row.name,
      avatar_url: row.avatar_url,
      gh_token: ghToken,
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
