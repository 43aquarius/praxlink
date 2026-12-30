import React, { useEffect, useMemo, useRef, useState } from 'react';
import { useI18n } from '../i18n';
import { PairingModal } from './PairingModal';
import type {
  DockerContainer,
  NodeInfo,
  NodeInvokeResult,
  PairingClaimedInfo,
  ProcessEntry,
  SysInfo,
  WindowEntry,
} from '../types';

type SubTab = 'telemetry' | 'screen' | 'shell' | 'windows' | 'docker' | 'actions';

interface TopologyViewProps {
  onNodesChange?: (nodes: NodeInfo[]) => void;
  trustedNodes: string[];
  pendingCount: number;
  onToggleNodeTrust: (nodeId: string, trusted: boolean) => Promise<void>;
  onOpenApprovals: () => void;
  lastPairingClaimed?: PairingClaimedInfo | null;
}

function normalizeWindows(raw: unknown): WindowEntry[] {
  let data: unknown = raw;
  if (typeof data === 'string') {
    const trimmed = data.trim();
    if (!trimmed) return [];
    if (trimmed.startsWith('[') || trimmed.startsWith('{')) {
      try {
        data = JSON.parse(trimmed);
      } catch {
        // fall through to plain-text parsing
      }
    }
    if (typeof data === 'string') {
      // Fallback parser for plain wmctrl -lp output: <wid> <desktop> <pid> <host> <title...>
      const out: WindowEntry[] = [];
      for (const line of data.split(/\r?\n/)) {
        const t = line.trim();
        if (!t) continue;
        const m = t.match(/^\S+\s+\S+\s+(\d+)\s+\S+\s+(.*)$/);
        if (m) {
          out.push({ pid: Number(m[1]), process: '-', title: m[2].trim() });
        } else {
          out.push({ title: t });
        }
      }
      return out;
    }
  }
  let arr: unknown[] = [];
  if (Array.isArray(data)) {
    arr = data;
  } else if (data && typeof data === 'object') {
    const obj = data as Record<string, unknown>;
    if (Array.isArray(obj.windows)) {
      arr = obj.windows;
    } else {
      arr = [obj];
    }
  }
  return arr
    .filter((item): item is Record<string, unknown> => Boolean(item && typeof item === 'object'))
    .map((item) => {
      const rawPid = item.pid ?? item.Id ?? item.PID;
      const pidNum = typeof rawPid === 'number' ? rawPid : Number(rawPid);
      const proc = item.process ?? item.ProcessName ?? item.app ?? item.App;
      const title = item.title ?? item.MainWindowTitle ?? item.Title;
      return {
        pid: Number.isFinite(pidNum) ? pidNum : undefined,
        process: proc !== undefined && proc !== null ? String(proc) : undefined,
        title: title !== undefined && title !== null ? String(title) : undefined,
      };
    })
    .filter((w) => w.pid !== undefined || w.process || w.title);
}

const SHELL_PRESETS = ['uptime', 'df -h', 'free -h', 'git status -sb', 'whoami'];

export const TopologyView: React.FC<TopologyViewProps> = ({
  onNodesChange,
  trustedNodes,
  pendingCount,
  onToggleNodeTrust,
  onOpenApprovals,
  lastPairingClaimed = null,
}) => {
  const { t } = useI18n();
  const [nodes, setNodes] = useState<NodeInfo[]>([]);
  const [fleetSysInfo, setFleetSysInfo] = useState<Record<string, SysInfo>>({});
  const [activeNode, setActiveNode] = useState<string>('local');
  const [checkedNodes, setCheckedNodes] = useState<string[]>(['local']);
  const [subTab, setSubTab] = useState<SubTab>('telemetry');
  const [loading, setLoading] = useState(false);
  const [pairOpen, setPairOpen] = useState(false);

  const [shellCmd, setShellCmd] = useState('');
  const [shellRunning, setShellRunning] = useState(false);
  const [shellResults, setShellResults] = useState<NodeInvokeResult[]>([]);

  const [windows, setWindows] = useState<WindowEntry[]>([]);
  const [winFilter, setWinFilter] = useState('');
  const [winLoading, setWinLoading] = useState(false);
  const [winError, setWinError] = useState<string | null>(null);

  const [containers, setContainers] = useState<DockerContainer[]>([]);
  const [dockerLoading, setDockerLoading] = useState(false);
  const [dockerError, setDockerError] = useState<string | null>(null);
  const [dockerLogs, setDockerLogs] = useState<{ name: string; text: string } | null>(null);

  const [notifyTitle, setNotifyTitle] = useState('PraxLink');
  const [notifyMsg, setNotifyMsg] = useState('');
  const [openTarget, setOpenTarget] = useState('');
  const [clipText, setClipText] = useState('');
  const [actionRunning, setActionRunning] = useState(false);
  const [actionResults, setActionResults] = useState<NodeInvokeResult[]>([]);

  const [confirmKillPid, setConfirmKillPid] = useState<number | null>(null);
  const [busyTrustNode, setBusyTrustNode] = useState<string | null>(null);
  const [screenImg, setScreenImg] = useState<string | null>(null);
  const [screenMeta, setScreenMeta] = useState<{ ms: number; kb: number; dims?: string } | null>(null);
  const [screenErr, setScreenErr] = useState<string | null>(null);
  const [screenLoading, setScreenLoading] = useState(false);
  const [screenGrid, setScreenGrid] = useState(false);
  const [screenSharp, setScreenSharp] = useState(false);
  const [screenVirtual, setScreenVirtual] = useState(false);
  const [screenLive, setScreenLive] = useState(false);
  const screenReqRef = useRef(0);
  const winReqRef = useRef(0);
  const dockerReqRef = useRef(0);
  const procReqRef = useRef(0);

  const [allProcesses, setAllProcesses] = useState<ProcessEntry[]>([]);
  const [procTotal, setProcTotal] = useState<number>(0);
  const [procCpuUnit, setProcCpuUnit] = useState<'pct' | 'sec'>('pct');
  const [procLoading, setProcLoading] = useState(false);
  const [procError, setProcError] = useState<string | null>(null);
  const [procFilter, setProcFilter] = useState('');
  const [procSortKey, setProcSortKey] = useState<'mem' | 'cpu' | 'pid' | 'name'>('mem');
  const [procSortDesc, setProcSortDesc] = useState(true);

  const captureScreen = async (nodeId: string) => {
    const reqId = ++screenReqRef.current;
    setScreenLoading(true);
    setScreenErr(null);
    try {
      const nodeObj = nodes.find((x) => x.id === nodeId);
      const isAndroid = (nodeObj?.os || '').toLowerCase() === 'android';
      const args: Record<string, unknown> = {
        max_edge: screenSharp ? 960 : 480,
        jpeg_quality: screenSharp ? 68 : 45,
        grid: screenGrid,
        include_base64: true,
      };
      if (isAndroid && screenVirtual) {
        args.virtual_display = true;
      }
      const res = await invokeNode(nodeId, 'desktop_screenshot', args);
      if (reqId !== screenReqRef.current) return;
      if (!res.ok) {
        setScreenErr(res.error || t('unknownError'));
        return;
      }
      let payload: unknown = res.result;
      if (typeof payload === 'string') {
        try {
          payload = JSON.parse(payload);
        } catch {
          // leave as string
        }
      }
      const obj = payload && typeof payload === 'object' ? (payload as Record<string, unknown>) : null;
      const b64 = obj
        ? ((obj.image_base64 || obj.base64 || obj.data) as string | undefined)
        : undefined;
      if (!b64) {
        setScreenErr(
          (obj && typeof obj.error === 'string' && obj.error) || t('unknownError')
        );
        return;
      }
      const mime = (obj && typeof obj.mime_type === 'string' ? obj.mime_type : 'image/jpeg');
      const src = b64.startsWith('data:') ? b64 : `data:${mime};base64,${b64}`;
      const w = obj && typeof obj.width === 'number' ? obj.width : undefined;
      const h = obj && typeof obj.height === 'number' ? obj.height : undefined;
      setScreenImg(src);
      setScreenMeta({
        ms: res.duration_ms,
        kb: Math.max(1, Math.round((b64.length * 3) / 4 / 1024)),
        dims: w && h ? `${w}×${h}` : undefined,
      });
    } catch (e) {
      if (reqId === screenReqRef.current) setScreenErr(String(e));
    } finally {
      if (reqId === screenReqRef.current) setScreenLoading(false);
    }
  };

  const formatUptime = (sec: number): string => {
    const d = Math.floor(sec / 86400);
    const h = Math.floor((sec % 86400) / 3600);
    const m = Math.floor((sec % 3600) / 60);
    return d > 0 ? t('uptimeDHM', { d, h, m }) : t('uptimeHM', { h, m });
  };

  const formatInvokeOutput = (res: NodeInvokeResult): string => {
    if (!res.ok) return res.error || t('unknownError');
    const r = res.result;
    if (typeof r === 'string') return r;
    if (r && typeof r === 'object') {
      const obj = r as Record<string, unknown>;
      if (typeof obj.output === 'string') {
        const code =
          obj.exit_code !== undefined ? `exit_code=${obj.exit_code} status=${obj.status}\n` : '';
        return `${code}${obj.output}`;
      }
      return JSON.stringify(r, null, 2);
    }
    return String(r ?? '');
  };

  const loadFleet = async () => {
    setLoading(true);
    try {
      const [nRes, fRes] = await Promise.all([
        fetch('/api/nodes').then((r) => r.json()),
        fetch('/api/fleet/sysinfo?top_processes=8').then((r) => r.json()),
      ]);
      if (Array.isArray(nRes)) {
        setNodes(nRes);
        onNodesChange?.(nRes);
        const ids = nRes.map((n: NodeInfo) => n.id);
        setActiveNode((prev) => (ids.includes(prev) ? prev : ids[0] || 'local'));
        setCheckedNodes((prev) => {
          const valid = prev.filter((id) => ids.includes(id));
          return valid.length > 0 ? valid : ids.slice(0, 1);
        });
      }
      if (fRes && typeof fRes === 'object') {
        setFleetSysInfo(fRes as Record<string, SysInfo>);
      }
    } catch {
      // ignore transient network errors
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    void loadFleet();
    const timer = window.setInterval(() => {
      if (!document.hidden) void loadFleet();
    }, 12000);
    const onVisible = () => {
      if (!document.hidden) void loadFleet();
    };
    document.addEventListener('visibilitychange', onVisible);
    return () => {
      window.clearInterval(timer);
      document.removeEventListener('visibilitychange', onVisible);
    };
  }, []);

  const invokeNode = async (
    nodeId: string,
    tool: string,
    args: Record<string, unknown> = {}
  ): Promise<NodeInvokeResult> => {
    const res = await fetch(`/api/nodes/${encodeURIComponent(nodeId)}/invoke`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ tool, args }),
    });
    return res.json();
  };

  const broadcastInvoke = async (
    targetNodes: string[],
    tool: string,
    args: Record<string, unknown> = {}
  ): Promise<NodeInvokeResult[]> => {
    const res = await fetch('/api/nodes/broadcast', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ nodes: targetNodes, tool, args }),
    });
    const data = await res.json();
    return Array.isArray(data.results) ? data.results : [];
  };

  const loadProcesses = async (nodeId: string) => {
    const reqId = ++procReqRef.current;
    setProcLoading(true);
    setProcError(null);
    try {
      const res = await fetch(`/api/nodes/${encodeURIComponent(nodeId)}/processes`);
      const data = await res.json();
      if (reqId !== procReqRef.current) return;
      if (data && typeof data === 'object' && Array.isArray(data.processes)) {
        const list = (data.processes as Array<Record<string, unknown>>).map((p) => ({
          pid: Number(p.pid ?? 0),
          name: String(p.name ?? ''),
          cpu_pct: Number(p.cpu_pct ?? 0),
          mem_mb: Number(p.mem_mb ?? 0),
          status: p.status ? String(p.status) : undefined,
        }));
        setAllProcesses(list);
        setProcTotal(typeof data.total === 'number' ? data.total : list.length);
        setProcCpuUnit(data.cpu_unit === 'sec' ? 'sec' : 'pct');
        if (data.error) setProcError(String(data.error));
      } else {
        setAllProcesses([]);
        setProcTotal(0);
        if (data?.error) setProcError(String(data.error));
      }
    } catch (e) {
      if (reqId === procReqRef.current) setProcError(String(e));
    } finally {
      if (reqId === procReqRef.current) setProcLoading(false);
    }
  };

  const loadWindows = async (nodeId: string) => {
    const reqId = ++winReqRef.current;
    setWinLoading(true);
    setWinError(null);
    try {
      const res = await invokeNode(nodeId, 'pc_window_list', {});
      if (reqId !== winReqRef.current) return;
      if (!res.ok) {
        setWinError(res.error || t('failedListWindows'));
        setWindows([]);
      } else {
        setWindows(normalizeWindows(res.result));
      }
    } catch (e) {
      if (reqId === winReqRef.current) setWinError(String(e));
    } finally {
      if (reqId === winReqRef.current) setWinLoading(false);
    }
  };

  const loadDocker = async (nodeId: string) => {
    const reqId = ++dockerReqRef.current;
    setDockerLoading(true);
    setDockerError(null);
    setDockerLogs(null);
    try {
      const res = await invokeNode(nodeId, 'ops_docker_ps', { all: true });
      if (reqId !== dockerReqRef.current) return;
      if (!res.ok) {
        setDockerError(res.error || t('dockerUnavailable'));
        setContainers([]);
      } else if (Array.isArray(res.result)) {
        setContainers(res.result as DockerContainer[]);
      } else {
        setContainers([]);
      }
    } catch (e) {
      if (reqId === dockerReqRef.current) setDockerError(String(e));
    } finally {
      if (reqId === dockerReqRef.current) setDockerLoading(false);
    }
  };

  useEffect(() => {
    setConfirmKillPid(null);
    if (subTab === 'telemetry') loadProcesses(activeNode);
    if (subTab === 'windows') loadWindows(activeNode);
    if (subTab === 'docker') loadDocker(activeNode);
  }, [activeNode, subTab]);

  useEffect(() => {
    setScreenLive(false);
    setScreenImg(null);
    setScreenMeta(null);
    setScreenErr(null);
  }, [activeNode]);

  useEffect(() => {
    if (subTab !== 'screen' && screenLive) {
      setScreenLive(false);
    }
  }, [subTab, screenLive]);

  useEffect(() => {
    if (subTab !== 'screen' || !screenLive) return;
    let cancelled = false;
    let timer: number | undefined;
    const tick = async () => {
      if (cancelled) return;
      if (!document.hidden) {
        await captureScreen(activeNode);
      }
      if (!cancelled) {
        timer = window.setTimeout(() => {
          void tick();
        }, 1000);
      }
    };
    void tick();
    return () => {
      cancelled = true;
      if (timer !== undefined) window.clearTimeout(timer);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [subTab, screenLive, activeNode, screenGrid, screenSharp, screenVirtual]);

  const toggleChecked = (id: string, e: React.MouseEvent) => {
    e.stopPropagation();
    setCheckedNodes((prev) =>
      prev.includes(id) ? prev.filter((x) => x !== id) : [...prev, id]
    );
  };

  const handleRunShell = async (broadcast: boolean) => {
    const cmd = shellCmd.trim();
    if (!cmd) return;
    const targets = broadcast
      ? checkedNodes.length > 0
        ? checkedNodes
        : [activeNode]
      : [activeNode];
    setShellRunning(true);
    try {
      const results =
        targets.length === 1
          ? [await invokeNode(targets[0], 'shell_exec', { command: cmd, timeout_sec: 15 })]
          : await broadcastInvoke(targets, 'shell_exec', { command: cmd, timeout_sec: 15 });
      setShellResults(results);
    } finally {
      setShellRunning(false);
    }
  };

  const handleKillProcess = async (pid: number) => {
    try {
      await invokeNode(activeNode, 'pc_process_kill', { pid });
    } catch {
      // ignore
    } finally {
      setConfirmKillPid(null);
      void loadFleet();
      void loadProcesses(activeNode);
    }
  };

  const handleDockerAction = async (container: string, action: string) => {
    setDockerLoading(true);
    try {
      await invokeNode(activeNode, 'ops_docker_action', { container, action });
    } catch (e) {
      setDockerError(String(e));
    } finally {
      await loadDocker(activeNode);
    }
  };

  const handleDockerLogs = async (container: string) => {
    try {
      const res = await invokeNode(activeNode, 'ops_docker_logs', { container, tail: 80 });
      setDockerLogs({ name: container, text: formatInvokeOutput(res) });
    } catch (e) {
      setDockerError(String(e));
    }
  };

  const runQuickAction = async (
    broadcast: boolean,
    tool: string,
    args: Record<string, unknown>
  ) => {
    const targets = broadcast
      ? checkedNodes.length > 0
        ? checkedNodes
        : [activeNode]
      : [activeNode];
    setActionRunning(true);
    try {
      const results =
        targets.length === 1
          ? [await invokeNode(targets[0], tool, args)]
          : await broadcastInvoke(targets, tool, args);
      setActionResults(results);
    } finally {
      setActionRunning(false);
    }
  };

  const activeSys = fleetSysInfo[activeNode];
  const filteredWindows = useMemo(() => {
    const q = winFilter.trim().toLowerCase();
    if (!q) return windows;
    return windows.filter(
      (w) =>
        (w.title || '').toLowerCase().includes(q) ||
        (w.process || '').toLowerCase().includes(q) ||
        String(w.pid || '').includes(q)
    );
  }, [windows, winFilter]);

  const effectiveProcesses = allProcesses.length > 0 ? allProcesses : (activeSys?.top_processes ?? []);
  const effectiveProcTotal = procTotal > 0 ? procTotal : (activeSys?.total_processes ?? effectiveProcesses.length);

  const toggleProcSort = (key: 'mem' | 'cpu' | 'pid' | 'name') => {
    if (procSortKey === key) {
      setProcSortDesc((d) => !d);
    } else {
      setProcSortKey(key);
      setProcSortDesc(key !== 'name' && key !== 'pid');
    }
  };

  const filteredProcesses = useMemo(() => {
    const q = procFilter.trim().toLowerCase();
    const list = q
      ? effectiveProcesses.filter(
          (p) => p.name.toLowerCase().includes(q) || String(p.pid).includes(q)
        )
      : [...effectiveProcesses];
    const dir = procSortDesc ? -1 : 1;
    list.sort((a, b) => {
      if (procSortKey === 'name') return a.name.localeCompare(b.name) * dir;
      if (procSortKey === 'pid') return (a.pid - b.pid) * dir;
      if (procSortKey === 'cpu') return (a.cpu_pct - b.cpu_pct) * dir;
      return (a.mem_mb - b.mem_mb) * dir;
    });
    return list;
  }, [effectiveProcesses, procFilter, procSortKey, procSortDesc]);

  const trustedSet = useMemo(() => new Set(trustedNodes), [trustedNodes]);
  const activeNodeObj = useMemo(() => nodes.find((n) => n.id === activeNode), [nodes, activeNode]);
  const isActiveAndroid = (activeNodeObj?.os || '').toLowerCase() === 'android';

  const { avgCpu, avgRam } = useMemo(() => {
    const valid = nodes
      .map((n) => fleetSysInfo[n.id])
      .filter((i): i is SysInfo => Boolean(i && i.cpu && i.memory));
    if (valid.length === 0) return { avgCpu: null as number | null, avgRam: null as number | null };
    return {
      avgCpu: valid.reduce((a, b) => a + b.cpu.global_usage_pct, 0) / valid.length,
      avgRam: valid.reduce((a, b) => a + b.memory.usage_pct, 0) / valid.length,
    };
  }, [nodes, fleetSysInfo]);

  const barTone = (pct: number) =>
    pct >= 85 ? 'bar-danger' : pct >= 65 ? 'bar-warn' : 'bar-ok';

  return (
    <div className="panel">
      <div className="kpi-grid">
        <div className="kpi-card">
          <span className="kpi-label">{t('kpiOnlineNodes')}</span>
          <strong className="kpi-value tabular">{nodes.length}</strong>
        </div>
        <div className="kpi-card kpi-trust" onClick={onOpenApprovals} role="button" tabIndex={0}>
          <span className="kpi-label">{t('kpiTrustedNodes')}</span>
          <strong className="kpi-value tabular">{trustedNodes.length}</strong>
        </div>
        <div
          className={`kpi-card ${pendingCount > 0 ? 'kpi-warn' : ''}`}
          onClick={onOpenApprovals}
          role="button"
          tabIndex={0}
        >
          <span className="kpi-label">{t('kpiPendingL2')}</span>
          <strong className="kpi-value tabular">{pendingCount}</strong>
        </div>
        <div className="kpi-card">
          <span className="kpi-label">{t('kpiClusterLoad')}</span>
          <strong className="kpi-value kpi-value-sm tabular">
            {avgCpu !== null && avgRam !== null
              ? `CPU ${avgCpu.toFixed(0)}% · RAM ${avgRam.toFixed(0)}%`
              : '—'}
          </strong>
        </div>
      </div>
      <div className="panel-toolbar">
        <div className="toolbar-left">
          <h3>{t('meshTitle', { count: nodes.length })}</h3>
          <span className="badge">{t('badgeActive', { id: activeNode })}</span>
          <span className="badge">{t('badgeChecked', { count: checkedNodes.length })}</span>
        </div>
        <div className="toolbar-left">
          <button
            className="btn"
            onClick={() => setCheckedNodes(nodes.map((n) => n.id))}
            disabled={nodes.length === 0}
          >
            {t('selectAll')}
          </button>
          <button
            className="btn"
            onClick={() =>
              setCheckedNodes(nodes.filter((n) => n.id !== 'local').map((n) => n.id))
            }
            disabled={nodes.length <= 1}
          >
            {t('remoteOnly')}
          </button>
          <button className="btn" onClick={() => setCheckedNodes([])}>
            {t('clearBtn')}
          </button>
          <button className="btn btn-accent" onClick={() => setPairOpen(true)}>
            {t('pairAndroidBtn')}
          </button>
          <button className="btn btn-primary" onClick={loadFleet} disabled={loading}>
            {loading ? t('refreshing') : t('refreshFleet')}
          </button>
        </div>
      </div>

      <div className="node-grid">
        {nodes.map((n) => {
          const info = fleetSysInfo[n.id];
          const isActive = activeNode === n.id;
          const isChecked = checkedNodes.includes(n.id);
          const isTrusted = trustedSet.has(n.id);
          return (
            <div
              key={n.id}
              onClick={() => setActiveNode(n.id)}
              className={`node-card node-clickable ${n.id === 'local' ? 'node-hub' : ''} ${
                isActive ? 'node-selected' : ''
              } ${isTrusted ? 'node-trusted' : ''}`}
            >
              <div className="node-card-header">
                <div className="node-card-title-group">
                  <input
                    type="checkbox"
                    checked={isChecked}
                    onChange={() => {}}
                    onClick={(e) => toggleChecked(n.id, e)}
                    title={t('includeBroadcastTitle')}
                  />
                  <span className="status-dot online" />
                  <strong className="node-id-text">{n.id}</strong>
                  <span className="badge">{n.id === 'local' ? t('roleHub') : t('roleRunner')}</span>
                </div>
                <button
                  type="button"
                  className={`trust-chip ${isTrusted ? 'on' : ''}`}
                  disabled={busyTrustNode === n.id}
                  title={t('trustToggleTitle')}
                  onClick={async (e) => {
                    e.stopPropagation();
                    setBusyTrustNode(n.id);
                    try {
                      await onToggleNodeTrust(n.id, !isTrusted);
                    } finally {
                      setBusyTrustNode(null);
                    }
                  }}
                >
                  <span className="trust-chip-dot" />
                  {isTrusted ? t('trustOnLabel') : t('trustOffLabel')}
                </button>
              </div>

              <div className="node-meta">
                <span>
                  {n.os}/{n.arch}
                  {info?.hostname ? ` · ${info.hostname}` : ''}
                </span>
                {info?.uptime_sec !== undefined && (
                  <span>{t('uptimeLabel', { val: formatUptime(info.uptime_sec) })}</span>
                )}
              </div>

              {info?.cpu && info?.memory ? (
                <div className="mini-metrics">
                  <div className="mini-metric-row">
                    <span>{t('cpuShort', { val: info.cpu.global_usage_pct.toFixed(0) })}</span>
                    <div className="progress-bar mini-bar">
                      <div
                        className={`progress-fill ${barTone(info.cpu.global_usage_pct)}`}
                        style={{ width: `${Math.min(100, info.cpu.global_usage_pct)}%` }}
                      />
                    </div>
                  </div>
                  <div className="mini-metric-row">
                    <span>{t('ramShort', { val: info.memory.usage_pct.toFixed(0) })}</span>
                    <div className="progress-bar mini-bar">
                      <div
                        className={`progress-fill ${barTone(info.memory.usage_pct)}`}
                        style={{ width: `${Math.min(100, info.memory.usage_pct)}%` }}
                      />
                    </div>
                  </div>
                </div>
              ) : info?.error ? (
                <div className="muted" style={{ marginTop: 6 }}>
                  {t('telemetryErrShort', { msg: info.error.slice(0, 60) })}
                </div>
              ) : (
                <div className="muted" style={{ marginTop: 6 }}>
                  {t('collectingTelemetry')}
                </div>
              )}
            </div>
          );
        })}
      </div>

      <div className="control-deck">
        <div className="panel-toolbar">
          <div className="toolbar-left">
            {(
              [
                ['telemetry', t('subTabTelemetry')],
                ['screen', t('subTabScreen')],
                ['shell', t('subTabShell')],
                ['windows', t('subTabWindows')],
                ['docker', t('subTabDocker')],
                ['actions', t('subTabActions')],
              ] as Array<[SubTab, string]>
            ).map(([key, label]) => (
              <button
                key={key}
                className={`btn ${subTab === key ? 'btn-primary' : ''}`}
                onClick={() => setSubTab(key)}
              >
                {label}
              </button>
            ))}
          </div>
          <span className="muted">
            {t('inspectingLabel')}
            <strong>{activeNode}</strong>
            {checkedNodes.length > 1
              ? t('broadcastTargetsLabel', { list: checkedNodes.join(', ') })
              : ''}
          </span>
        </div>

        {subTab === 'telemetry' && (
          <div className="telemetry-section">
            {activeSys?.error && <div className="alert-error">{activeSys.error}</div>}
            {activeSys?.cpu && activeSys?.memory ? (
              <>
                <div className="metric-grid">
                  <div className="metric-card">
                    <div className="metric-label">
                      {t('cpuUsageLabel', { cores: activeSys.cpu.cores })}
                    </div>
                    <div className="metric-value">
                      {activeSys.cpu.global_usage_pct.toFixed(1)}%
                    </div>
                    <div className="progress-bar">
                      <div
                        className="progress-fill"
                        style={{ width: `${Math.min(100, activeSys.cpu.global_usage_pct)}%` }}
                      />
                    </div>
                    <div className="metric-sub">
                      {t('loadAvgLabel', { val: activeSys.cpu.load_avg.join(' / ') })}
                    </div>
                  </div>

                  <div className="metric-card">
                    <div className="metric-label">{t('memoryLabel')}</div>
                    <div className="metric-value">{activeSys.memory.usage_pct.toFixed(1)}%</div>
                    <div className="progress-bar">
                      <div
                        className="progress-fill"
                        style={{ width: `${Math.min(100, activeSys.memory.usage_pct)}%` }}
                      />
                    </div>
                    <div className="metric-sub">
                      {activeSys.memory.used_mb} MB / {activeSys.memory.total_mb} MB
                    </div>
                  </div>

                  <div className="metric-card">
                    <div className="metric-label">
                      {t('hostUptimeLabel', { node: activeNode })}
                    </div>
                    <div className="metric-value">{formatUptime(activeSys.uptime_sec)}</div>
                    <div className="metric-sub">
                      {activeSys.hostname} · {activeSys.os_name} {activeSys.os_version} (
                      {activeSys.arch})
                    </div>
                  </div>
                </div>

                {activeSys.disks && activeSys.disks.length > 0 && (
                  <div>
                    <h4>{t('disksTitle')}</h4>
                    <div className="metric-grid">
                      {activeSys.disks.slice(0, 6).map((d, i) => (
                        <div key={i} className="metric-card">
                          <div className="metric-label">
                            {d.mount_point} ({d.fs})
                          </div>
                          <div className="metric-sub">
                            {t('diskFreeSub', {
                              avail: d.available_gb.toFixed(1),
                              total: d.total_gb.toFixed(1),
                              pct: d.usage_pct.toFixed(0),
                            })}
                          </div>
                          <div className="progress-bar" style={{ marginTop: 6 }}>
                            <div
                              className="progress-fill"
                              style={{ width: `${Math.min(100, d.usage_pct)}%` }}
                            />
                          </div>
                        </div>
                      ))}
                    </div>
                  </div>
                )}

                <div className="proc-table-wrap">
                  <div className="proc-header-row">
                    <h4>
                      {t('allProcessesTitle', {
                        node: activeNode,
                        shown: filteredProcesses.length,
                        total: effectiveProcTotal,
                      })}
                    </h4>
                    <div className="action-row" style={{ flex: '1 1 280px', maxWidth: 460 }}>
                      <input
                        className="text-input"
                        placeholder={t('procFilterPlaceholder')}
                        value={procFilter}
                        onChange={(e) => setProcFilter(e.target.value)}
                      />
                      <button
                        className="btn"
                        onClick={() => loadProcesses(activeNode)}
                        disabled={procLoading}
                      >
                        {procLoading ? t('loading') : t('refreshProcesses')}
                      </button>
                    </div>
                  </div>
                  {procError && <div className="alert-error">{procError}</div>}
                  {procLoading && filteredProcesses.length === 0 ? (
                    <div className="empty-box">{t('loadingProcesses')}</div>
                  ) : filteredProcesses.length === 0 ? (
                    <div className="empty-box">{t('noMatchingProcesses')}</div>
                  ) : (
                    <div className="proc-scroll-wrap">
                      <table className="data-table">
                        <thead>
                          <tr>
                            <th className="th-sortable" onClick={() => toggleProcSort('pid')}>
                              {t('thPid')}{procSortKey === 'pid' ? (procSortDesc ? ' ▼' : ' ▲') : ''}
                            </th>
                            <th className="th-sortable" onClick={() => toggleProcSort('name')}>
                              {t('thName')}{procSortKey === 'name' ? (procSortDesc ? ' ▼' : ' ▲') : ''}
                            </th>
                            <th className="th-sortable" onClick={() => toggleProcSort('cpu')}>
                              {procCpuUnit === 'sec' ? t('thCpuSec') : t('thCpu')}
                              {procSortKey === 'cpu' ? (procSortDesc ? ' ▼' : ' ▲') : ''}
                            </th>
                            <th className="th-sortable" onClick={() => toggleProcSort('mem')}>
                              {t('thMem')}{procSortKey === 'mem' ? (procSortDesc ? ' ▼' : ' ▲') : ''}
                            </th>
                            <th>{t('thAction')}</th>
                          </tr>
                        </thead>
                        <tbody>
                          {filteredProcesses.map((p) => (
                            <tr key={p.pid}>
                              <td className="tabular">{p.pid}</td>
                              <td>{p.name}</td>
                              <td className="tabular">
                                {procCpuUnit === 'sec'
                                  ? `${p.cpu_pct.toFixed(1)}s`
                                  : `${p.cpu_pct.toFixed(1)}%`}
                              </td>
                              <td className="tabular">{p.mem_mb} MB</td>
                              <td>
                                {confirmKillPid === p.pid ? (
                                  <span className="toolbar-left">
                                    <button
                                      className="btn-xs btn-danger"
                                      onClick={() => handleKillProcess(p.pid)}
                                    >
                                      {t('confirmKill')}
                                    </button>
                                    <button
                                      className="btn-xs"
                                      onClick={() => setConfirmKillPid(null)}
                                    >
                                      {t('cancelBtn')}
                                    </button>
                                  </span>
                                ) : (
                                  <button
                                    className="btn-xs btn-danger"
                                    onClick={() => setConfirmKillPid(p.pid)}
                                  >
                                    {t('killBtn')}
                                  </button>
                                )}
                              </td>
                            </tr>
                          ))}
                        </tbody>
                      </table>
                    </div>
                  )}
                </div>
              </>
            ) : (
              <div className="empty-box">{t('loadingTelemetry', { node: activeNode })}</div>
            )}
          </div>
        )}

        {subTab === 'screen' && (
          <div className="telemetry-section">
            <div className="panel-toolbar">
              <div className="toolbar-left">
                <button
                  className="btn btn-primary"
                  disabled={screenLoading}
                  onClick={() => captureScreen(activeNode)}
                >
                  {screenLoading ? t('capturingScreen') : t('captureScreen')}
                </button>
                <button
                  type="button"
                  className={`btn ${screenLive ? 'btn-danger' : ''}`}
                  onClick={() => setScreenLive((v) => !v)}
                >
                  {screenLive ? t('screenLiveStop') : t('screenLiveStart')}
                </button>
                <label className="check-pill">
                  <input
                    type="checkbox"
                    checked={screenGrid}
                    onChange={(e) => setScreenGrid(e.target.checked)}
                  />
                  <span>{t('screenGridLabel')}</span>
                </label>
                <button
                  type="button"
                  className={`btn ${screenSharp ? 'btn-primary' : ''}`}
                  onClick={() => setScreenSharp((v) => !v)}
                >
                  {screenSharp ? t('screenQualityStd') : t('screenQualityFast')}
                </button>
                {isActiveAndroid && (
                  <label className="check-pill">
                    <input
                      type="checkbox"
                      checked={screenVirtual}
                      onChange={(e) => setScreenVirtual(e.target.checked)}
                    />
                    <span>{t('screenVirtualLabel')}</span>
                  </label>
                )}
              </div>
              {screenMeta && (
                <span className="stat-pill tabular">
                  {t('screenMeta', { ms: screenMeta.ms, size: screenMeta.dims ? `${screenMeta.dims} · ${screenMeta.kb} KB` : `${screenMeta.kb} KB` })}
                </span>
              )}
            </div>
            {screenErr && <div className="alert-error">{screenErr}</div>}
            {screenImg ? (
              <div className="screen-frame">
                <img src={screenImg} alt={activeNode} className="screen-img" />
              </div>
            ) : (
              <div className="empty-box">{t('screenEmptyHint')}</div>
            )}
          </div>
        )}

        {subTab === 'shell' && (
          <div className="telemetry-section">
            <div className="preset-row">
              <span className="muted">{t('shellPresetsLabel')}</span>
              {SHELL_PRESETS.map((cmd) => (
                <button
                  key={cmd}
                  type="button"
                  className="preset-chip"
                  onClick={() => setShellCmd(cmd)}
                >
                  {cmd}
                </button>
              ))}
            </div>
                        <div className="action-row">
              <input
                className="text-input"
                placeholder={t('shellPlaceholder')}
                value={shellCmd}
                onChange={(e) => setShellCmd(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' && !shellRunning) handleRunShell(false);
                }}
              />
              <button
                className="btn btn-primary"
                disabled={shellRunning || !shellCmd.trim()}
                onClick={() => handleRunShell(false)}
              >
                {t('runOnNode', { node: activeNode })}
              </button>
              <button
                className="btn btn-success"
                disabled={shellRunning || !shellCmd.trim() || checkedNodes.length === 0}
                onClick={() => handleRunShell(true)}
              >
                {t('broadcastCount', { count: checkedNodes.length })}
              </button>
            </div>

            {shellResults.length > 0 && (
              <div className="result-grid">
                {shellResults.map((r, idx) => (
                  <div
                    key={`${r.node}-${idx}`}
                    className={`result-card ${r.ok ? 'result-ok' : 'result-err'}`}
                  >
                    <div className="node-card-header">
                      <span className={`status-dot ${r.ok ? 'online' : 'offline'}`} />
                      <strong>{r.node}</strong>
                      <span className="badge">{r.ok ? t('statusOk') : t('statusError')}</span>
                      <span className="muted">{r.duration_ms}ms</span>
                    </div>
                    <pre className="cmd-output">{formatInvokeOutput(r)}</pre>
                  </div>
                ))}
              </div>
            )}
          </div>
        )}

        {subTab === 'windows' && (
          <div className="telemetry-section">
            <div className="action-row">
              <input
                className="text-input"
                placeholder={t('winFilterPlaceholder')}
                value={winFilter}
                onChange={(e) => setWinFilter(e.target.value)}
              />
              <button className="btn" onClick={() => loadWindows(activeNode)} disabled={winLoading}>
                {winLoading ? t('loading') : t('refreshWindows')}
              </button>
            </div>
            {winError && <div className="alert-error">{winError}</div>}
            {filteredWindows.length === 0 ? (
              <div className="empty-box">{t('noMatchingWindows', { node: activeNode })}</div>
            ) : (
              <table className="data-table">
                <thead>
                  <tr>
                    <th>{t('thPid')}</th>
                    <th>{t('thProcess')}</th>
                    <th>{t('thWindowTitle')}</th>
                  </tr>
                </thead>
                <tbody>
                  {filteredWindows.map((w, i) => (
                    <tr key={`${w.pid}-${i}`}>
                      <td>{w.pid ?? '-'}</td>
                      <td>{w.process ?? '-'}</td>
                      <td>{w.title ?? '-'}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            )}
          </div>
        )}

        {subTab === 'docker' && (
          <div className="telemetry-section">
            <div className="panel-toolbar">
              <h4>{t('dockerTitle', { node: activeNode })}</h4>
              <button
                className="btn"
                onClick={() => loadDocker(activeNode)}
                disabled={dockerLoading}
              >
                {dockerLoading ? t('loading') : t('refreshDocker')}
              </button>
            </div>
            {dockerError && <div className="alert-error">{dockerError}</div>}
            {containers.length === 0 && !dockerError ? (
              <div className="empty-box">{t('noDockerContainers', { node: activeNode })}</div>
            ) : containers.length > 0 ? (
              <table className="data-table">
                <thead>
                  <tr>
                    <th>{t('thName')}</th>
                    <th>{t('thImage')}</th>
                    <th>{t('thState')}</th>
                    <th>{t('thStatus')}</th>
                    <th>{t('thActions')}</th>
                  </tr>
                </thead>
                <tbody>
                  {containers.map((c, idx) => {
                    const cid = c.name || c.id || String(idx);
                    return (
                      <tr key={cid}>
                        <td>{c.name || c.id}</td>
                        <td>{c.image}</td>
                        <td>
                          <span className="badge">{c.state}</span>
                        </td>
                        <td>{c.status}</td>
                        <td className="toolbar-left">
                          <button
                            className="btn-xs btn-success"
                            onClick={() => handleDockerAction(cid, 'start')}
                          >
                            {t('dockerStart')}
                          </button>
                          <button
                            className="btn-xs btn-primary"
                            onClick={() => handleDockerAction(cid, 'restart')}
                          >
                            {t('dockerRestart')}
                          </button>
                          <button
                            className="btn-xs btn-danger"
                            onClick={() => handleDockerAction(cid, 'stop')}
                          >
                            {t('dockerStop')}
                          </button>
                          <button className="btn-xs" onClick={() => handleDockerLogs(cid)}>
                            {t('dockerLogs')}
                          </button>
                        </td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            ) : null}

            {dockerLogs && (
              <div className="result-card">
                <div className="panel-toolbar">
                  <strong>{t('logsTitle', { name: dockerLogs.name })}</strong>
                  <button className="btn-xs" onClick={() => setDockerLogs(null)}>
                    {t('closeBtn')}
                  </button>
                </div>
                <pre className="cmd-output">{dockerLogs.text}</pre>
              </div>
            )}
          </div>
        )}

        {subTab === 'actions' && (
          <div className="telemetry-section">
            <div className="policy-grid">
              <div className="policy-card">
                <h4>{t('cardNotifyTitle')}</h4>
                <div className="stack-form">
                  <input
                    className="text-input"
                    placeholder={t('notifyTitlePlaceholder')}
                    value={notifyTitle}
                    onChange={(e) => setNotifyTitle(e.target.value)}
                  />
                  <input
                    className="text-input"
                    placeholder={t('notifyMsgPlaceholder')}
                    value={notifyMsg}
                    onChange={(e) => setNotifyMsg(e.target.value)}
                  />
                  <div className="toolbar-left">
                    <button
                      className="btn btn-primary"
                      disabled={actionRunning || !notifyMsg.trim()}
                      onClick={() =>
                        runQuickAction(false, 'pc_notify', {
                          title: notifyTitle || 'PraxLink',
                          message: notifyMsg,
                        })
                      }
                    >
                      {t('sendToNode', { node: activeNode })}
                    </button>
                    <button
                      className="btn btn-success"
                      disabled={actionRunning || !notifyMsg.trim() || checkedNodes.length === 0}
                      onClick={() =>
                        runQuickAction(true, 'pc_notify', {
                          title: notifyTitle || 'PraxLink',
                          message: notifyMsg,
                        })
                      }
                    >
                      {t('broadcastCount', { count: checkedNodes.length })}
                    </button>
                  </div>
                </div>
              </div>

              <div className="policy-card">
                <h4>{t('cardOpenTitle')}</h4>
                <div className="stack-form">
                  <input
                    className="text-input"
                    placeholder={t('openTargetPlaceholder')}
                    value={openTarget}
                    onChange={(e) => setOpenTarget(e.target.value)}
                  />
                  <div className="toolbar-left">
                    <button
                      className="btn btn-primary"
                      disabled={actionRunning || !openTarget.trim()}
                      onClick={() => runQuickAction(false, 'pc_open', { target: openTarget })}
                    >
                      {t('openOnNode', { node: activeNode })}
                    </button>
                    <button
                      className="btn btn-success"
                      disabled={actionRunning || !openTarget.trim() || checkedNodes.length === 0}
                      onClick={() => runQuickAction(true, 'pc_open', { target: openTarget })}
                    >
                      {t('broadcastCount', { count: checkedNodes.length })}
                    </button>
                  </div>
                </div>
              </div>

              <div className="policy-card">
                <h4>{t('cardClipTitle')}</h4>
                <div className="stack-form">
                  <input
                    className="text-input"
                    placeholder={t('clipPlaceholder')}
                    value={clipText}
                    onChange={(e) => setClipText(e.target.value)}
                  />
                  <div className="toolbar-left">
                    <button
                      className="btn"
                      disabled={actionRunning}
                      onClick={() => runQuickAction(false, 'pc_clipboard', { action: 'read' })}
                    >
                      {t('readNode', { node: activeNode })}
                    </button>
                    <button
                      className="btn btn-primary"
                      disabled={actionRunning || !clipText}
                      onClick={() =>
                        runQuickAction(false, 'pc_clipboard', { action: 'write', text: clipText })
                      }
                    >
                      {t('writeNode', { node: activeNode })}
                    </button>
                    <button
                      className="btn btn-success"
                      disabled={actionRunning || !clipText || checkedNodes.length === 0}
                      onClick={() =>
                        runQuickAction(true, 'pc_clipboard', { action: 'write', text: clipText })
                      }
                    >
                      {t('syncToCount', { count: checkedNodes.length })}
                    </button>
                  </div>
                </div>
              </div>
            </div>

            {actionResults.length > 0 && (
              <div className="result-grid">
                {actionResults.map((r, idx) => (
                  <div
                    key={`${r.node}-${idx}`}
                    className={`result-card ${r.ok ? 'result-ok' : 'result-err'}`}
                  >
                    <div className="node-card-header">
                      <span className={`status-dot ${r.ok ? 'online' : 'offline'}`} />
                      <strong>{r.node}</strong>
                      <span className="badge">{r.ok ? t('statusOk') : t('statusError')}</span>
                      <span className="muted">{r.duration_ms}ms</span>
                    </div>
                    <pre className="cmd-output">{formatInvokeOutput(r)}</pre>
                  </div>
                ))}
              </div>
            )}
          </div>
        )}
      </div>
      <PairingModal
        open={pairOpen}
        onClose={() => setPairOpen(false)}
        lastClaimed={lastPairingClaimed}
        onPairedSuccess={() => {
          window.setTimeout(() => void loadFleet(), 800);
        }}
      />
    </div>
  );
};
