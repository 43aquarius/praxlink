import React, { useCallback, useEffect, useMemo, useState } from 'react';
import { useI18n } from '../i18n';
import type { HubCandidate, PairingClaimedInfo, PairingTicketResponse } from '../types';
import { encodeQr, qrToSvgPath } from '../utils/qr';

interface PairingModalProps {
  open: boolean;
  onClose: () => void;
  lastClaimed: PairingClaimedInfo | null;
  onPairedSuccess?: () => void;
}

export const PairingModal: React.FC<PairingModalProps> = ({
  open,
  onClose,
  lastClaimed,
  onPairedSuccess,
}) => {
  const { t } = useI18n();
  const [ticket, setTicket] = useState<PairingTicketResponse | null>(null);
  const [candidates, setCandidates] = useState<HubCandidate[]>([]);
  const [hubUrlInput, setHubUrlInput] = useState('');
  const [nodeIdInput, setNodeIdInput] = useState('');
  const [trustNode, setTrustNode] = useState(true);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [remainingSec, setRemainingSec] = useState<number>(0);
  const [copied, setCopied] = useState(false);
  const [claimedInfo, setClaimedInfo] = useState<PairingClaimedInfo | null>(null);

  const generateTicket = useCallback(
    async (opts?: { hubUrl?: string; nodeId?: string; trust?: boolean }) => {
      setLoading(true);
      setError(null);
      setClaimedInfo(null);
      try {
        const body: Record<string, unknown> = {
          trust_node: opts?.trust ?? trustNode,
        };
        const targetHub = (opts?.hubUrl ?? hubUrlInput).trim();
        if (targetHub) body.hub_url = targetHub;
        const targetId = (opts?.nodeId ?? nodeIdInput).trim();
        if (targetId) body.node_id = targetId;

        const resp = await fetch('/api/pairing/create', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify(body),
        });
        const data = (await resp.json()) as PairingTicketResponse;
        if (!resp.ok || !data.ok) {
          setError(data.error || `HTTP ${resp.status}`);
          return;
        }
        setTicket(data);
        if (Array.isArray(data.candidates)) {
          setCandidates(data.candidates);
        }
        if (!targetHub && data.hub_ws_url) {
          setHubUrlInput(data.hub_ws_url);
        }
        const rem = Math.max(0, Math.round((data.expires_at_ms - Date.now()) / 1000));
        setRemainingSec(rem);
      } catch (e) {
        setError(String(e));
      } finally {
        setLoading(false);
      }
    },
    [hubUrlInput, nodeIdInput, trustNode]
  );

  useEffect(() => {
    if (!open) return;
    setClaimedInfo(null);
    setCopied(false);
    void generateTicket({ hubUrl: '', nodeId: '', trust: true });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open]);

  useEffect(() => {
    if (!open || !ticket || claimedInfo) return;
    const timer = window.setInterval(() => {
      const rem = Math.max(0, Math.round((ticket.expires_at_ms - Date.now()) / 1000));
      setRemainingSec(rem);
    }, 1000);
    return () => window.clearInterval(timer);
  }, [open, ticket, claimedInfo]);

  useEffect(() => {
    if (!open || !ticket || !lastClaimed) return;
    if (lastClaimed.code_prefix && lastClaimed.code_prefix === ticket.code_prefix) {
      setClaimedInfo(lastClaimed);
      onPairedSuccess?.();
    }
  }, [open, ticket, lastClaimed, onPairedSuccess]);

  useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onClose();
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [open, onClose]);

  const qrSvg = useMemo(() => {
    if (!ticket?.qr_uri) return null;
    try {
      const m = encodeQr(ticket.qr_uri);
      return qrToSvgPath(m, 4);
    } catch {
      return null;
    }
  }, [ticket?.qr_uri]);

  if (!open) return null;

  const isExpired = Boolean(ticket && !claimedInfo && remainingSec <= 0);
  const isLoopback = Boolean(
    ticket?.hub_ws_url &&
      /\/\/(127\.0\.0\.1|localhost|\[::1\])([:/]|$)/i.test(ticket.hub_ws_url)
  );
  const mm = String(Math.floor(remainingSec / 60)).padStart(2, '0');
  const ss = String(remainingSec % 60).padStart(2, '0');

  const handleCopyUri = async () => {
    if (!ticket?.qr_uri) return;
    try {
      await navigator.clipboard.writeText(ticket.qr_uri);
      setCopied(true);
      window.setTimeout(() => setCopied(false), 1800);
    } catch {
      // ignore
    }
  };

  return (
    <div className="modal-backdrop" onClick={onClose} role="dialog" aria-modal="true">
      <div className="modal-card pairing-modal" onClick={(e) => e.stopPropagation()}>
        <div className="modal-header">
          <div>
            <h3>{t('pairModalTitle')}</h3>
            <p className="muted pair-subtitle">{t('pairModalSubtitle')}</p>
          </div>
          <button className="btn" onClick={onClose}>
            ✕
          </button>
        </div>

        <div className="pairing-grid">
          <div className="pairing-qr-col">
            {claimedInfo ? (
              <div className="pairing-success-box">
                <div className="pairing-success-icon">✓</div>
                <h4>{t('pairSuccessTitle')}</h4>
                <p className="muted">
                  {t('pairSuccessBody', {
                    node: claimedInfo.node_id,
                    model: claimedInfo.device_model || 'Android',
                  })}
                </p>
                {claimedInfo.trusted && (
                  <span className="badge ok">{t('pairTrustedBadge')}</span>
                )}
                <button className="btn btn-primary" onClick={onClose}>
                  {t('pairDoneBtn')}
                </button>
              </div>
            ) : (
              <>
                <div className={`qr-frame ${isExpired ? 'qr-expired' : ''}`}>
                  {qrSvg ? (
                    <svg
                      viewBox={qrSvg.viewBox}
                      className="qr-svg"
                      shapeRendering="crispEdges"
                      aria-label="Android Pairing QR Code"
                    >
                      <rect width="100%" height="100%" fill="#ffffff" />
                      <path d={qrSvg.path} fill="#0f172a" />
                    </svg>
                  ) : (
                    <div className="qr-placeholder">
                      {loading ? t('pairGenerating') : t('pairNoQr')}
                    </div>
                  )}
                  {isExpired && (
                    <div className="qr-expired-overlay">
                      <span>{t('pairExpired')}</span>
                      <button
                        className="btn btn-primary"
                        onClick={() => void generateTicket()}
                        disabled={loading}
                      >
                        {t('pairRegenerateBtn')}
                      </button>
                    </div>
                  )}
                </div>

                <div className="pair-meta-row">
                  <span className={`badge ${isExpired ? 'err' : 'ok'}`}>
                    {isExpired
                      ? t('pairExpired')
                      : t('pairCountdown', { time: `${mm}:${ss}` })}
                  </span>
                  <span className="badge">{t('pairOneTimeBadge')}</span>
                </div>

                {isLoopback && (
                  <div className="pair-warn">{t('pairLoopbackWarn')}</div>
                )}

                {ticket?.qr_uri && (
                  <div className="pair-uri-row">
                    <input
                      className="input mono pair-uri-input"
                      readOnly
                      value={ticket.qr_uri}
                      onFocus={(e) => e.currentTarget.select()}
                    />
                    <button className="btn" onClick={() => void handleCopyUri()}>
                      {copied ? t('pairCopied') : t('pairCopyUri')}
                    </button>
                  </div>
                )}
              </>
            )}
          </div>

          <div className="pairing-form-col">
            <label className="pair-field">
              <span>{t('pairHubUrlLabel')}</span>
              {candidates.length > 0 && (
                <select
                  className="input"
                  value={
                    candidates.some((c) => c.ws_url === hubUrlInput) ? hubUrlInput : '__custom__'
                  }
                  onChange={(e) => {
                    if (e.target.value !== '__custom__') {
                      setHubUrlInput(e.target.value);
                      void generateTicket({ hubUrl: e.target.value });
                    }
                  }}
                >
                  {candidates.map((c) => (
                    <option key={c.ws_url} value={c.ws_url}>
                      {c.label}
                    </option>
                  ))}
                  <option value="__custom__">{t('pairCustomOption')}</option>
                </select>
              )}
              <input
                className="input mono"
                value={hubUrlInput}
                onChange={(e) => setHubUrlInput(e.target.value)}
                placeholder={t('pairHubUrlPlaceholder')}
              />
            </label>

            <label className="pair-field">
              <span>{t('pairNodeIdLabel')}</span>
              <input
                className="input mono"
                value={nodeIdInput}
                onChange={(e) => setNodeIdInput(e.target.value)}
                placeholder={t('pairNodeIdPlaceholder')}
              />
            </label>

            <label className="pair-check">
              <input
                type="checkbox"
                checked={trustNode}
                onChange={(e) => setTrustNode(e.target.checked)}
              />
              <span>{t('pairTrustNodeLabel')}</span>
            </label>

            {error && <div className="pair-err">{error}</div>}

            <div className="pair-actions">
              <button
                className="btn btn-primary"
                onClick={() => void generateTicket()}
                disabled={loading}
              >
                {loading ? t('pairGenerating') : t('pairRegenerateBtn')}
              </button>
            </div>

            <ol className="pair-steps muted">
              <li>{t('pairStep1')}</li>
              <li>{t('pairStep2')}</li>
              <li>{t('pairStep3')}</li>
            </ol>
          </div>
        </div>
      </div>
    </div>
  );
};
