/* PraxLink MV3 Browser Bridge Service Worker (clean-room, zero external deps) */

const STORAGE_KEY = 'praxlink_bridge_config';
const ALARM_KEEPALIVE = 'praxlink_bridge_keepalive';
const ALARM_IDLE_DETACH = 'praxlink_bridge_idle_detach';
const DEFAULT_CONFIG = {
  port: 9334,
  token: '',
  profileAlias: 'default',
  idleDetachSec: 60,
  enabled: true,
};

let ws = null;
let reconnectTimer = null;
let reconnectDelayMs = 1000;
let connectionState = 'disconnected'; // 'disconnected' | 'connecting' | 'connected' | 'auth_error'
let lastError = '';
let bridgeVersion = '';
let attachedTabs = new Map(); // tabId (number) -> lastUsedMs (number)

function detectBrowserFamily() {
  const ua = (navigator.userAgent || '').toLowerCase();
  if (ua.includes('edg/')) return 'edge';
  if (ua.includes('brave')) return 'brave';
  if (ua.includes('chrome/')) return 'chrome';
  return 'chromium';
}

function generateProfileId() {
  if (typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function') {
    return 'ext_' + crypto.randomUUID().replace(/-/g, '').slice(0, 12);
  }
  return 'ext_' + Math.random().toString(16).slice(2, 14);
}

async function loadConfig() {
  const stored = await chrome.storage.local.get(STORAGE_KEY);
  const raw = stored[STORAGE_KEY] || {};
  const cfg = {
    ...DEFAULT_CONFIG,
    ...raw,
  };
  if (!cfg.profileId) {
    cfg.profileId = generateProfileId();
    await chrome.storage.local.set({ [STORAGE_KEY]: cfg });
  }
  return cfg;
}

async function saveConfig(partial) {
  const current = await loadConfig();
  const next = {
    ...current,
    ...partial,
    port: Number(partial.port ?? current.port) || 9334,
    idleDetachSec: Math.max(0, Number(partial.idleDetachSec ?? current.idleDetachSec) || 0),
    profileAlias: String(partial.profileAlias ?? current.profileAlias ?? 'default').trim() || 'default',
    token: String(partial.token ?? current.token ?? '').trim(),
  };
  await chrome.storage.local.set({ [STORAGE_KEY]: next });
  return next;
}

function isDebuggableTab(tab) {
  if (!tab || typeof tab.id !== 'number') return false;
  const u = tab.url || tab.pendingUrl || '';
  if (!u) return true;
  return !(
    u.startsWith('chrome://') ||
    u.startsWith('edge://') ||
    u.startsWith('devtools://') ||
    u.startsWith('chrome-extension://') ||
    u.startsWith('extension://')
  );
}

async function queryTabsSnapshot() {
  const tabs = await chrome.tabs.query({});
  return tabs
    .filter(isDebuggableTab)
    .map((t) => ({
      id: String(t.id),
      title: t.title || '',
      url: t.url || t.pendingUrl || '',
      active: Boolean(t.active),
    }));
}

function updateBadge() {
  if (connectionState === 'connected') {
    const count = attachedTabs.size;
    chrome.action.setBadgeText({ text: count > 0 ? String(count) : 'ON' });
    chrome.action.setBadgeBackgroundColor({ color: '#4F6B36' });
  } else if (connectionState === 'connecting') {
    chrome.action.setBadgeText({ text: '...' });
    chrome.action.setBadgeBackgroundColor({ color: '#8A5A12' });
  } else if (connectionState === 'auth_error') {
    chrome.action.setBadgeText({ text: 'ERR' });
    chrome.action.setBadgeBackgroundColor({ color: '#A63D2F' });
  } else {
    chrome.action.setBadgeText({ text: '' });
  }
}

function sendJson(obj) {
  if (ws && ws.readyState === WebSocket.OPEN) {
    ws.send(JSON.stringify(obj));
    return true;
  }
  return false;
}

async function ensureDebuggerAttached(tabId) {
  if (!attachedTabs.has(tabId)) {
    try {
      await chrome.debugger.attach({ tabId }, '1.3');
    } catch (err) {
      const msg = String(err && err.message ? err.message : err);
      if (!msg.toLowerCase().includes('another debugger is already attached')) {
        throw err;
      }
    }
  }
  attachedTabs.set(tabId, Date.now());
  updateBadge();
}

async function detachTab(tabId) {
  if (!attachedTabs.has(tabId)) return false;
  attachedTabs.delete(tabId);
  try {
    await chrome.debugger.detach({ tabId });
  } catch (_) {
    // Tab may already be closed or manually detached
  }
  updateBadge();
  return true;
}

async function detachAllTabs() {
  const ids = Array.from(attachedTabs.keys());
  let count = 0;
  for (const id of ids) {
    if (await detachTab(id)) count += 1;
  }
  return count;
}

async function sweepIdleDebuggerTabs() {
  const cfg = await loadConfig();
  if (!cfg.idleDetachSec || cfg.idleDetachSec <= 0) return;
  const cutoff = Date.now() - cfg.idleDetachSec * 1000;
  for (const [tabId, lastUsed] of Array.from(attachedTabs.entries())) {
    if (lastUsed < cutoff) {
      await detachTab(tabId);
    }
  }
}

async function handleBridgeRequest(msg) {
  const id = msg.id;
  const op = msg.op;
  const params = msg.params || {};

  try {
    let result = {};
    if (op === 'list_tabs') {
      const tabs = await queryTabsSnapshot();
      result = { tabs };
    } else if (op === 'create_tab') {
      const url = typeof params.url === 'string' && params.url.trim() ? params.url.trim() : 'about:blank';
      const tab = await chrome.tabs.create({ url, active: false });
      result = {
        id: String(tab.id),
        title: tab.title || '',
        url: tab.pendingUrl || tab.url || url,
      };
    } else if (op === 'close_tab') {
      const tabId = Number(msg.tab_id);
      if (!Number.isFinite(tabId)) throw new Error('close_tab requires numeric tab_id');
      await detachTab(tabId);
      await chrome.tabs.remove(tabId);
      result = { closed: true };
    } else if (op === 'activate_tab') {
      const tabId = Number(msg.tab_id);
      if (!Number.isFinite(tabId)) throw new Error('activate_tab requires numeric tab_id');
      await chrome.tabs.update(tabId, { active: true });
      result = { activated: true };
    } else if (op === 'detach') {
      if (msg.tab_id !== undefined && msg.tab_id !== null && String(msg.tab_id).trim() !== '') {
        const tabId = Number(msg.tab_id);
        const detached = Number.isFinite(tabId) ? await detachTab(tabId) : false;
        result = { detached };
      } else {
        const detached_count = await detachAllTabs();
        result = { detached_count };
      }
    } else if (op === 'cdp') {
      const tabId = Number(msg.tab_id);
      const method = msg.method;
      if (!Number.isFinite(tabId)) throw new Error('cdp requires numeric tab_id');
      if (!method || typeof method !== 'string') throw new Error('cdp requires method');
      await ensureDebuggerAttached(tabId);
      const cdpRes = await chrome.debugger.sendCommand({ tabId }, method, params);
      attachedTabs.set(tabId, Date.now());
      result = cdpRes || {};
    } else {
      throw new Error(`Unsupported extension bridge op: ${op}`);
    }

    sendJson({ type: 'response', id, ok: true, result });
  } catch (err) {
    const errText = err && err.message ? err.message : String(err);
    sendJson({ type: 'response', id, ok: false, error: errText });
  }
}

function clearReconnect() {
  if (reconnectTimer !== null) {
    clearTimeout(reconnectTimer);
    reconnectTimer = null;
  }
}

function scheduleReconnect() {
  clearReconnect();
  const delay = reconnectDelayMs;
  reconnectDelayMs = Math.min(reconnectDelayMs * 2, 15000);
  reconnectTimer = setTimeout(() => {
    reconnectTimer = null;
    connectBridge();
  }, delay);
}

function disconnectBridge() {
  clearReconnect();
  if (ws) {
    try {
      ws.onopen = null;
      ws.onmessage = null;
      ws.onerror = null;
      ws.onclose = null;
      ws.close();
    } catch (_) {}
    ws = null;
  }
  connectionState = 'disconnected';
  updateBadge();
}

async function connectBridge(force = false) {
  const cfg = await loadConfig();
  if (!cfg.enabled) {
    disconnectBridge();
    lastError = 'Disabled by user';
    return;
  }
  if (!cfg.token) {
    disconnectBridge();
    connectionState = 'auth_error';
    lastError = 'Missing bridge token (copy from .praxlink/browser-bridge-token.txt)';
    updateBadge();
    return;
  }
  if (!force && ws && (ws.readyState === WebSocket.OPEN || ws.readyState === WebSocket.CONNECTING)) {
    return;
  }
  disconnectBridge();
  connectionState = 'connecting';
  lastError = '';
  updateBadge();

  const port = Number(cfg.port) || 9334;
  const url = `ws://127.0.0.1:${port}/ws?token=${encodeURIComponent(cfg.token)}`;

  try {
    const socket = new WebSocket(url);
    ws = socket;

    socket.onopen = async () => {
      if (ws !== socket) return;
      reconnectDelayMs = 1000;
      connectionState = 'connected';
      lastError = '';
      updateBadge();
      const tabs = await queryTabsSnapshot().catch(() => []);
      const manifest = chrome.runtime.getManifest();
      sendJson({
        type: 'hello',
        profile_id: cfg.profileId,
        profile_alias: cfg.profileAlias || 'default',
        browser: detectBrowserFamily(),
        extension_version: manifest.version || '0.1.0',
        tabs,
      });
    };

    socket.onmessage = (event) => {
      let msg;
      try {
        msg = JSON.parse(event.data);
      } catch (_) {
        return;
      }
      if (msg.type === 'welcome') {
        bridgeVersion = msg.bridge_version || '';
      } else if (msg.type === 'request') {
        handleBridgeRequest(msg);
      }
    };

    socket.onerror = () => {
      if (ws !== socket) return;
      if (connectionState === 'connecting') {
        lastError = `Unable to connect to ws://127.0.0.1:${port}/ws (check PraxLink node & token)`;
      }
    };

    socket.onclose = (ev) => {
      if (ws !== socket) return;
      ws = null;
      if (ev.code === 1008 || ev.code === 4001) {
        connectionState = 'auth_error';
        lastError = 'Rejected by bridge (check Bearer token)';
      } else {
        connectionState = 'disconnected';
        if (!lastError) {
          lastError = `Disconnected (code ${ev.code})`;
        }
      }
      updateBadge();
      scheduleReconnect();
    };
  } catch (err) {
    connectionState = 'disconnected';
    lastError = String(err && err.message ? err.message : err);
    updateBadge();
    scheduleReconnect();
  }
}

async function broadcastTabsUpdate() {
  if (connectionState !== 'connected') return;
  const tabs = await queryTabsSnapshot().catch(() => []);
  sendJson({ type: 'tabs_update', tabs });
}

chrome.debugger.onDetach.addListener((source) => {
  if (source && typeof source.tabId === 'number') {
    attachedTabs.delete(source.tabId);
    updateBadge();
  }
});

chrome.tabs.onRemoved.addListener((tabId) => {
  if (attachedTabs.has(tabId)) {
    attachedTabs.delete(tabId);
    updateBadge();
  }
  broadcastTabsUpdate();
});

chrome.tabs.onCreated.addListener(() => broadcastTabsUpdate());
chrome.tabs.onUpdated.addListener((_tabId, changeInfo) => {
  if (changeInfo.status === 'complete' || changeInfo.title || changeInfo.url) {
    broadcastTabsUpdate();
  }
});

chrome.alarms.onAlarm.addListener((alarm) => {
  if (alarm.name === ALARM_KEEPALIVE) {
    if (connectionState === 'connected') {
      sendJson({ type: 'heartbeat', ts: Date.now() });
    } else {
      connectBridge(false);
    }
  } else if (alarm.name === ALARM_IDLE_DETACH) {
    sweepIdleDebuggerTabs();
  }
});

function setupAlarms() {
  chrome.alarms.create(ALARM_KEEPALIVE, { periodInMinutes: 0.5 });
  chrome.alarms.create(ALARM_IDLE_DETACH, { periodInMinutes: 0.5 });
}

chrome.runtime.onInstalled.addListener(() => {
  setupAlarms();
  connectBridge(false);
});

chrome.runtime.onStartup.addListener(() => {
  setupAlarms();
  connectBridge(false);
});

chrome.runtime.onMessage.addListener((req, _sender, sendResponse) => {
  (async () => {
    if (req.cmd === 'get_status') {
      const cfg = await loadConfig();
      sendResponse({
        config: cfg,
        connectionState,
        lastError,
        bridgeVersion,
        attachedCount: attachedTabs.size,
      });
    } else if (req.cmd === 'save_and_reconnect') {
      const cfg = await saveConfig(req.config || {});
      reconnectDelayMs = 1000;
      await connectBridge(true);
      sendResponse({ ok: true, config: cfg, connectionState, lastError });
    } else if (req.cmd === 'detach_all') {
      const count = await detachAllTabs();
      sendResponse({ ok: true, detached: count });
    } else {
      sendResponse({ ok: false, error: 'unknown command' });
    }
  })();
  return true;
});

setupAlarms();
connectBridge(false);
