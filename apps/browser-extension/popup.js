const els = {
  pill: document.getElementById('status-pill'),
  errorBox: document.getElementById('error-box'),
  alias: document.getElementById('profile-alias'),
  port: document.getElementById('bridge-port'),
  idleDetach: document.getElementById('idle-detach'),
  token: document.getElementById('bridge-token'),
  enabled: document.getElementById('bridge-enabled'),
  attachedCount: document.getElementById('attached-count'),
  profileIdMeta: document.getElementById('profile-id-meta'),
  bridgeVerMeta: document.getElementById('bridge-ver-meta'),
  form: document.getElementById('cfg-form'),
  detachBtn: document.getElementById('detach-btn'),
};

function renderStatus(res) {
  const state = res.connectionState || 'disconnected';
  els.pill.className = `pill ${state}`;
  const labels = {
    connected: 'Connected',
    connecting: 'Connecting...',
    auth_error: 'Token Error',
    disconnected: 'Disconnected',
  };
  els.pill.textContent = labels[state] || state;

  if (res.lastError && state !== 'connected') {
    els.errorBox.textContent = res.lastError;
    els.errorBox.classList.remove('hidden');
  } else {
    els.errorBox.classList.add('hidden');
  }

  els.attachedCount.textContent = String(res.attachedCount || 0);
  if (res.config) {
    els.profileIdMeta.textContent = `ID: ${res.config.profileId || '-'}`;
  }
  els.bridgeVerMeta.textContent = res.bridgeVersion ? `Hub v${res.bridgeVersion}` : '';
}

async function loadInitial() {
  const res = await chrome.runtime.sendMessage({ cmd: 'get_status' });
  if (res && res.config) {
    els.alias.value = res.config.profileAlias || 'default';
    els.port.value = String(res.config.port || 9334);
    els.idleDetach.value = String(res.config.idleDetachSec ?? 60);
    els.token.value = res.config.token || '';
    els.enabled.checked = res.config.enabled !== false;
  }
  if (res) renderStatus(res);
}

els.form.addEventListener('submit', async (ev) => {
  ev.preventDefault();
  const payload = {
    profileAlias: els.alias.value.trim() || 'default',
    port: Number(els.port.value) || 9334,
    idleDetachSec: Math.max(0, Number(els.idleDetach.value) || 0),
    token: els.token.value.trim(),
    enabled: els.enabled.checked,
  };
  await chrome.runtime.sendMessage({ cmd: 'save_and_reconnect', config: payload });
  setTimeout(async () => {
    const st = await chrome.runtime.sendMessage({ cmd: 'get_status' });
    if (st) renderStatus(st);
  }, 400);
});

els.detachBtn.addEventListener('click', async () => {
  await chrome.runtime.sendMessage({ cmd: 'detach_all' });
  const st = await chrome.runtime.sendMessage({ cmd: 'get_status' });
  if (st) renderStatus(st);
});

loadInitial();
