import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { ApprovalPolicyView } from './components/ApprovalPolicyView';
import { DiffViewer } from './components/DiffViewer';
import { TopologyView } from './components/TopologyView';
import { TunnelsView } from './components/TunnelsView';
import { useI18n } from './i18n';
import type { ApprovalDecision, ConsoleEvent, JobInfo, NodeInfo, PairingClaimedInfo, PendingApproval } from './types';

type Tab = 'stream' | 'topology' | 'diff' | 'approvals' | 'tunnels';

export const App: React.FC = () => {
  const { t, toggleLang } = useI18n();
  const [tab, setTab] = useState<Tab>('topology');
  const [connected, setConnected] = useState(false);
  const [hubVersion, setHubVersion] = useState<string>('0.1.34');
  const [events, setEvents] = useState<ConsoleEvent[]>([]);
  const [filter, setFilter] = useState<string>('all');
  const [nodeFilter, setNodeFilter] = useState<string>('all');
  const [streamQuery, setStreamQuery] = useState<string>('');
  const [nodes, setNodes] = useState<NodeInfo[]>([]);
  const [pending, setPending] = useState<PendingApproval[]>([]);
  const [trustedNodes, setTrustedNodes] = useState<string[]>([]);
  const [jobs, setJobs] = useState<JobInfo[]>([]);
  const [tokenIsolation, setTokenIsolation] = useState<boolean | null>(null);
  const [nodeIsolated, setNodeIsolated] = useState<boolean | null>(null);
  const [toolProfile, setToolProfile] = useState<string | null>(null);
  const [emergencyStopped, setEmergencyStopped] = useState<boolean>(false);
  const [emergencyReason, setEmergencyReason] = useState<string>('');
  const [addonSignal, setAddonSignal] = useState<number>(0);
  const [lastPairingClaimed, setLastPairingClaimed] = useState<PairingClaimedInfo | null>(null);
  const eventSeqRef = useRef<number>(0);
  const jobsTimerRef = useRef<number | null>(null);
  const nodesTimerRef = useRef<number | null>(null);
  const pendingTimerRef = useRef<number | null>(null);
  const hasConnectedOnceRef = useRef<boolean>(false);

  const refreshNodes = async () => {
    try {
      const res = await fetch('/api/nodes').then((r) => r.json());
      if (Array.isArray(res)) setNodes(res);
    } catch {
      // ignore
    }
  };

  const refreshPending = async () => {
    try {
      const res = await fetch('/api/approvals').then((r) => r.json());
      if (Array.isArray(res.pending)) setPending(res.pending);
      if (Array.isArray(res.trusted_nodes)) setTrustedNodes(res.trusted_nodes);
    } catch {
      // ignore
    }
  };

  const refreshJobs = async () => {
    try {
      const res = await fetch('/api/jobs').then((r) => r.json());
      if (Array.isArray(res)) setJobs(res);
    } catch {
      // ignore
    }
  };

  const refreshHealth = async () => {
    try {
      const res = await fetch('/health').then((r) => r.json());
      if (typeof res?.version === 'string' && res.version.trim()) setHubVersion(res.version.trim());
      if (typeof res?.token_isolation === 'boolean') setTokenIsolation(res.token_isolation);
      if (typeof res?.node_isolated === 'boolean') setNodeIsolated(res.node_isolated);
      if (typeof res?.tool_profile === 'string' && res.tool_profile.trim()) setToolProfile(res.tool_profile.trim());
      if (typeof res?.emergency_stopped === 'boolean') setEmergencyStopped(res.emergency_stopped);
      if (typeof res?.emergency_stop_reason === 'string') setEmergencyReason(res.emergency_stop_reason);
    } catch {
      // ignore
    }
  };

  const scheduleJobsRefresh = useCallback(() => {
    if (jobsTimerRef.current !== null) return;
    jobsTimerRef.current = window.setTimeout(() => {
      jobsTimerRef.current = null;
      void refreshJobs();
    }, 350);
  }, []);

  const scheduleNodesRefresh = useCallback(() => {
    if (nodesTimerRef.current !== null) return;
    nodesTimerRef.current = window.setTimeout(() => {
      nodesTimerRef.current = null;
      void refreshNodes();
    }, 350);
  }, []);

  const schedulePendingRefresh = useCallback(() => {
    if (pendingTimerRef.current !== null) return;
    pendingTimerRef.current = window.setTimeout(() => {
      pendingTimerRef.current = null;
      void refreshPending();
    }, 200);
  }, []);

  useEffect(() => {
    void refreshHealth();
    void refreshNodes();
    void refreshPending();
    void refreshJobs();

    const es = new EventSource('/api/events');
    es.onopen = () => {
      setConnected(true);
      if (hasConnectedOnceRef.current) {
        void refreshHealth();
        void refreshNodes();
        void refreshPending();
        void refreshJobs();
      }
      hasConnectedOnceRef.current = true;
    };
    es.onerror = () => setConnected(false);
    es.addEventListener('console', (e: MessageEvent) => {
      try {
        const d: ConsoleEvent = JSON.parse(e.data);
        d.ts = new Date().toLocaleTimeString();
        d._seq = ++eventSeqRef.current;
        setEvents((prev) => [d, ...prev].slice(0, 300));
        if (d.type === 'approval_requested') {
          schedulePendingRefresh();
        }
        if (d.type === 'job_log' || d.type === 'tool_finished') {
          scheduleJobsRefresh();
        }
        if (d.type === 'node_connected' || d.type === 'node_disconnected') {
          scheduleNodesRefresh();
        }
        if (d.type === 'emergency_stop') {
          setEmergencyStopped(Boolean(d.active));
          setEmergencyReason(d.reason || '');
          scheduleJobsRefresh();
          schedulePendingRefresh();
        }
        if (d.type === 'addon_status') {
          setAddonSignal((n) => n + 1);
        }
        if (d.type === 'pairing_claimed') {
          setLastPairingClaimed({
            code_prefix: d.code_prefix || '',
            node_id: d.node_id || '',
            device_model: d.device_model || '',
            trusted: Boolean(d.trusted),
          });
          scheduleNodesRefresh();
          schedulePendingRefresh();
        }
      } catch {
        // ignore malformed event
      }
    });

    return () => {
      es.close();
      if (jobsTimerRef.current !== null) window.clearTimeout(jobsTimerRef.current);
      if (nodesTimerRef.current !== null) window.clearTimeout(nodesTimerRef.current);
      if (pendingTimerRef.current !== null) window.clearTimeout(pendingTimerRef.current);
    };
  }, [scheduleJobsRefresh, scheduleNodesRefresh, schedulePendingRefresh]);

  useEffect(() => {
    const base = t('pageTitle');
    document.title = pending.length > 0 ? `(${pending.length}) ${base}` : base;
  }, [pending.length, t]);

  const handleDecide = async (id: string, decision: ApprovalDecision) => {
    try {
      await fetch(`/api/approvals/${encodeURIComponent(id)}/decide`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ decision }),
      });
    } catch {
      // ignore transient network error
    } finally {
      await refreshPending();
    }
  };

  const handleDecideAll = async (decision: 'approved_once' | 'rejected') => {
    const targets =
      decision === 'approved_once'
        ? pending.filter((p) => !p.is_sensitive_guard)
        : pending;
    await Promise.all(
      targets.map((p) =>
        fetch(`/api/approvals/${p.approval_id}/decide`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ decision }),
        }).catch(() => {})
      )
    );
    await refreshPending();
  };

  const handleToggleNodeTrust = async (nodeId: string, trusted: boolean) => {
    try {
      const res = await fetch(`/api/approvals/trusted-nodes/${encodeURIComponent(nodeId)}`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ trusted }),
      }).then((r) => r.json());
      if (Array.isArray(res?.trusted_nodes)) {
        setTrustedNodes(res.trusted_nodes);
      }
      await refreshPending();
    } catch {
      // ignore
    }
  };

  const handleKillJob = async (jobId: string) => {
    try {
      await fetch(`/api/jobs/${encodeURIComponent(jobId)}/kill`, { method: 'POST' });
    } catch {
      // ignore
    } finally {
      await refreshJobs();
    }
  };

  const handleEmergencyStop = async (reason = t('estopReasonBtn')) => {
    try {
      const res = await fetch('/api/emergency-stop', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ reason }),
      }).then((r) => r.json());
      if (res?.active) {
        setEmergencyStopped(true);
        setEmergencyReason(res.reason || reason);
        void refreshJobs();
        void refreshPending();
      }
    } catch {
      // ignore
    }
  };

  const handleResumeHub = async () => {
    try {
      await fetch('/api/emergency-stop/reset', { method: 'POST' });
      setEmergencyStopped(false);
      setEmergencyReason('');
    } catch {
      // ignore
    }
  };

  useEffect(() => {
    let lastEsc = 0;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key !== 'Escape') return;
      const now = Date.now();
      if (now - lastEsc < 600) {
        lastEsc = 0;
        if (!emergencyStopped) {
          void handleEmergencyStop(t('estopReasonShortcut'));
        }
      } else {
        lastEsc = now;
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [emergencyStopped, t]);

  const filteredEvents = useMemo(() => {
    const q = streamQuery.trim().toLowerCase();
    return events.filter((ev) => {
      if (nodeFilter !== 'all' && ev.node_id && ev.node_id !== nodeFilter) {
        return false;
      }
      if (filter === 'tools' && ev.type !== 'tool_started' && ev.type !== 'tool_finished') {
        return false;
      }
      if (filter === 'approvals' && ev.type !== 'approval_requested') {
        return false;
      }
      if (filter === 'jobs' && ev.type !== 'job_log') {
        return false;
      }
      if (q) {
        const hay = `${ev.tool || ''} ${ev.node_id || ''} ${ev.summary || ''} ${ev.args_summary || ''} ${ev.text || ''}`.toLowerCase();
        if (!hay.includes(q)) return false;
      }
      return true;
    });
  }, [events, filter, nodeFilter, streamQuery]);

  const streamStats = useMemo(() => {
    const finished = events.filter((e) => e.type === 'tool_finished');
    if (finished.length === 0) return null;
    const okCount = finished.filter((e) => e.ok !== false).length;
    const totalMs = finished.reduce((acc, e) => acc + (e.duration_ms || 0), 0);
    return {
      count: finished.length,
      pct: Math.round((okCount / finished.length) * 100),
      avgMs: Math.round(totalMs / finished.length),
    };
  }, [events]);

  const runningJobs = useMemo(() => jobs.filter((j) => j.status === 'running'), [jobs]);
  const pendingMap = useMemo(() => {
    const m = new Map<string, PendingApproval>();
    for (const p of pending) m.set(p.approval_id, p);
    return m;
  }, [pending]);

  const filterLabels: Record<'all' | 'tools' | 'approvals' | 'jobs', string> = {
    all: t('filterAll'),
    tools: t('filterTools'),
    approvals: t('filterApprovals'),
    jobs: t('filterJobs'),
  };

  return (
    <div className="app-shell">
      <header className="topbar">
        <div className="brand">
          <span className="brand-mark" aria-hidden="true">
            <svg width="18" height="18" viewBox="0 0 24 24" fill="none">
              <path d="M9.5 14.5L14.5 9.5" stroke="#A9502E" strokeWidth="2.2" strokeLinecap="round" />
              <path d="M6.5 3.5h4a3 3 0 0 1 3 3V8a1.5 1.5 0 0 1-3 0V6.5h-4A1.5 1.5 0 0 0 5 8v4h1.5a1.5 1.5 0 0 1 0 3H5a3 3 0 0 1-3-3V8a4.5 4.5 0 0 1 4.5-4.5z" fill="#A9502E" />
              <path d="M17.5 20.5h-4a3 3 0 0 1-3-3V16a1.5 1.5 0 0 1 3 0v1.5h4A1.5 1.5 0 0 0 19 16v-4h-1.5a1.5 1.5 0 0 1 0-3H19a3 3 0 0 1 3 3v4a4.5 4.5 0 0 1-4.5 4.5z" fill="#4F6B36" />
            </svg>
          </span>
          <div className="brand-text">
            <strong>PraxLink</strong>
            <span className="brand-sub">{t('brandSub', { version: hubVersion })}</span>
          </div>
        </div>

        <nav className="nav-tabs">
          <button
            className={`nav-tab ${tab === 'topology' ? 'active' : ''}`}
            onClick={() => setTab('topology')}
          >
            {t('tabTopology', { count: nodes.length || 1 })}
          </button>
          <button
            className={`nav-tab ${tab === 'stream' ? 'active' : ''}`}
            onClick={() => setTab('stream')}
          >
            {t('tabStream', { count: events.length })}
          </button>
          <button
            className={`nav-tab ${tab === 'approvals' ? 'active' : ''}`}
            onClick={() => setTab('approvals')}
          >
            {t('tabApprovals')}
            {pending.length > 0 && <span className="pill-alert">{pending.length}</span>}
          </button>
          <button
            className={`nav-tab ${tab === 'diff' ? 'active' : ''}`}
            onClick={() => setTab('diff')}
          >
            {t('tabDiff')}
          </button>
          <button
            className={`nav-tab ${tab === 'tunnels' ? 'active' : ''}`}
            onClick={() => setTab('tunnels')}
          >
            {t('tabTunnels')}
          </button>
        </nav>

        <div className="conn-status">
          <button
            className="btn-lang"
            onClick={toggleLang}
            title={t('langSwitchTitle')}
          >
            {t('langSwitchLabel')}
          </button>
          {emergencyStopped ? (
            <button
              className="estop-btn resumed"
              onClick={handleResumeHub}
              title={t('resumeHubTitle')}
            >
              {t('resumeHubBtn')}
            </button>
          ) : (
            <button
              className="estop-btn"
              onClick={() => handleEmergencyStop(t('estopReasonBtn'))}
              title={t('estopBtnTitle')}
            >
              {t('estopBtn')}
            </button>
          )}
          {tokenIsolation !== null && (
            <span
              className={`auth-badge ${nodeIsolated ? 'isolated' : 'legacy'}`}
              title={nodeIsolated ? t('tokenIsolatedTitle') : t('tokenSingleTitle')}
            >
              {nodeIsolated ? t('tokenIsolated') : t('tokenSingle')}
            </span>
          )}
          {toolProfile !== null && (
            <span
              className={`auth-badge ${toolProfile === 'compact' ? 'compact' : 'full'}`}
              title={toolProfile === 'compact' ? t('toolProfileCompactTitle') : t('toolProfileFullTitle')}
            >
              {toolProfile === 'compact' ? t('toolProfileCompact') : t('toolProfileFull')}
            </span>
          )}
          <span className={`sse-pill ${connected ? 'online' : 'offline'}`}>
            <span className={`status-dot ${connected ? 'online' : 'offline'}`} />
            <span>{connected ? t('sseLive') : t('sseReconnecting')}</span>
          </span>
        </div>
      </header>

      {emergencyStopped && (
        <div className="estop-banner">
          <span>
            <strong>{t('estopBannerTitle')}</strong> — {t('estopBannerBody')}
            {emergencyReason ? ` ${t('estopBannerReason', { reason: emergencyReason })}` : ''}
          </span>
          <button className="btn-xs estop-resume-btn" onClick={handleResumeHub}>
            {t('resumeOpsBtn')}
          </button>
        </div>
      )}

      {runningJobs.length > 0 && (
        <div className="jobs-banner">
          <span className="muted">{t('activeBgJobs')}</span>
          {runningJobs.map((j) => (
            <span key={j.job_id} className="job-chip">
              <code>{j.job_id}</code> {j.command.slice(0, 40)}
              <button className="btn-xs btn-danger" onClick={() => handleKillJob(j.job_id)}>
                {t('killBtn')}
              </button>
            </span>
          ))}
        </div>
      )}

      <main className="main-content">
        {tab === 'stream' && (
          <div className="panel">
            <div className="panel-toolbar">
              <div className="toolbar-left">
                {(['all', 'tools', 'approvals', 'jobs'] as const).map((f) => (
                  <button
                    key={f}
                    className={`btn ${filter === f ? 'btn-primary' : ''}`}
                    onClick={() => setFilter(f)}
                  >
                    {filterLabels[f]}
                  </button>
                ))}
                <select
                  className="select-input"
                  value={nodeFilter}
                  onChange={(e) => setNodeFilter(e.target.value)}
                >
                  <option value="all">{t('allNodes')}</option>
                  {nodes.map((n) => (
                    <option key={n.id} value={n.id}>
                      {t('nodePrefix', { id: n.id })}
                    </option>
                  ))}
                </select>
                <input
                  className="text-input stream-search"
                  value={streamQuery}
                  onChange={(e) => setStreamQuery(e.target.value)}
                  placeholder={t('streamSearchPlaceholder')}
                />
              </div>
              <div className="toolbar-right">
                {streamStats && (
                  <div className="stream-stats">
                    <span className="stat-pill">{t('statCalls', { count: streamStats.count })}</span>
                    <span className="stat-pill ok">{t('statSuccess', { pct: streamStats.pct })}</span>
                    <span className="stat-pill">{t('statAvgMs', { ms: streamStats.avgMs })}</span>
                  </div>
                )}
                <button className="btn" onClick={() => setEvents([])}>
                  {t('clearBtn')}
                </button>
              </div>
            </div>

            {filteredEvents.length === 0 ? (
              <div className="empty-box">{t('streamEmpty')}</div>
            ) : (
              <div className="event-feed">
                {filteredEvents.map((ev, idx) => {
                  const livePending = ev.approval_id ? pendingMap.get(ev.approval_id) : undefined;
                  const isGuard =
                    livePending?.is_sensitive_guard ||
                    (ev.args_summary || '').startsWith('[SENSITIVE GUARD:');
                  return (
                    <div key={ev._seq ?? idx} className={`event-row event-${ev.type}`}>
                      <div className="event-meta">
                        <span className="event-time">{ev.ts}</span>
                        <span className="event-type">{ev.type.toUpperCase()}</span>
                        {ev.node_id && <span className="badge">{ev.node_id}</span>}
                        {ev.risk && <span className={`badge risk-${ev.risk.toLowerCase()}`}>{ev.risk}</span>}
                        {ev.tool && <strong>{ev.tool}</strong>}
                        {ev.duration_ms !== undefined && (
                          <span className="muted tabular">{ev.duration_ms}ms</span>
                        )}
                      </div>
                      {ev.summary && <div className="event-body">{ev.summary}</div>}
                      {ev.text && (
                        <div className="event-body">
                          [{ev.stream}] {ev.text}
                        </div>
                      )}
                      {ev.type === 'approval_requested' && ev.approval_id && livePending && (
                        <div className="approval-inline">
                          <div className="event-body">{ev.args_summary}</div>
                          <div className="approval-actions">
                            <button
                              className="btn btn-success"
                              onClick={() => handleDecide(ev.approval_id!, 'approved_once')}
                            >
                              {t('approveOnce')}
                            </button>
                            {!isGuard && (
                              <>
                                <button
                                  className="btn btn-primary"
                                  onClick={() => handleDecide(ev.approval_id!, 'approved_session')}
                                >
                                  {t('approveSession')}
                                </button>
                                <button
                                  className="btn btn-trust"
                                  onClick={() => handleDecide(ev.approval_id!, 'approved_node')}
                                >
                                  {t('approveNodeShort')}
                                </button>
                              </>
                            )}
                            <button
                              className="btn btn-danger"
                              onClick={() => handleDecide(ev.approval_id!, 'rejected')}
                            >
                              {t('reject')}
                            </button>
                          </div>
                        </div>
                      )}
                    </div>
                  );
                })}
              </div>
            )}
          </div>
        )}

        {tab === 'topology' && (
          <TopologyView
            onNodesChange={setNodes}
            trustedNodes={trustedNodes}
            pendingCount={pending.length}
            onToggleNodeTrust={handleToggleNodeTrust}
            onOpenApprovals={() => setTab('approvals')}
            lastPairingClaimed={lastPairingClaimed}
          />
        )}
        {tab === 'diff' && <DiffViewer nodes={nodes} />}
        {tab === 'tunnels' && <TunnelsView refreshSignal={addonSignal} />}
        {tab === 'approvals' && (
          <ApprovalPolicyView
            nodes={nodes}
            trustedNodes={trustedNodes}
            pendingApprovals={pending}
            onDecide={handleDecide}
            onDecideAll={handleDecideAll}
            onToggleNodeTrust={handleToggleNodeTrust}
          />
        )}
      </main>
    </div>
  );
};
