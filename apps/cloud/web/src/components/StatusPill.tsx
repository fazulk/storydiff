import type { BuildStatus, RowDecision, Verdict } from "../api";

export function StatusPill(props: { status: BuildStatus; compact?: boolean }) {
  return (
    <span
      class={[
        "status-pill",
        `status-${props.status}`,
        { "status-compact": Boolean(props.compact) },
      ]}
    >
      <span class="status-dot" aria-hidden="true" />
      <span>{props.status}</span>
    </span>
  );
}

export function DecisionBadge(props: { decision: RowDecision }) {
  return (
    <span class={["decision-badge", `decision-${props.decision}`]}>
      {props.decision === "none" ? "" : props.decision}
    </span>
  );
}

export function VerdictChip(props: { verdict: Verdict }) {
  const label = () => {
    const v = props.verdict;
    if (v.kind === "changed") {
      return `${(v.diff_ratio * 100).toFixed(2)}%`;
    }
    return v.kind;
  };
  return <span class={["verdict-chip", `verdict-${props.verdict.kind}`]}>{label()}</span>;
}

export function relativeTime(iso: string): string {
  const ms = Date.now() - Date.parse(iso);
  if (!Number.isFinite(ms)) return iso;
  const sec = Math.max(0, Math.floor(ms / 1000));
  if (sec < 60) return `${sec}s ago`;
  const min = Math.floor(sec / 60);
  if (min < 60) return `${min}m ago`;
  const hr = Math.floor(min / 60);
  if (hr < 24) return `${hr}h ago`;
  const days = Math.floor(hr / 24);
  if (days < 30) return `${days}d ago`;
  return new Date(iso).toLocaleDateString();
}

export function formatDuration(ms: number | null | undefined): string {
  if (ms === null || ms === undefined) return "--";
  if (ms < 1000) return `${ms} ms`;
  return `${(ms / 1000).toFixed(1)} s`;
}
