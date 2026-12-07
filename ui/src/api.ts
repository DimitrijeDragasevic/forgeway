import type {
  AckAlarmRequest,
  AckAlarmResponse,
  ApprovePrRequest,
  ApprovePrResponse,
  ConsoleExtendedSnapshot,
  DashboardSnapshot,
  DestroyForkRequest,
  DestroyForkResponse,
  FeatureComparisonProfile,
  FeatureProfilesResponse,
  PushSubscribeResponse,
  PushSubscriptionRequest,
  SseConnectionState,
  VapidPublicKeyResponse,
} from './types';

function buildHeaders(token?: string, jsonBody = false): Record<string, string> {
  const headers: Record<string, string> = {};
  const trimmed = (token ?? '').trim();
  if (trimmed.length > 0) {
    headers['Authorization'] = `Bearer ${trimmed}`;
  }
  if (jsonBody) {
    headers['Content-Type'] = 'application/json';
  }
  return headers;
}

async function parseJsonOrError<T>(res: Response): Promise<T> {
  let payload: unknown = null;
  try {
    payload = await res.json();
  } catch {
    payload = null;
  }
  if (!res.ok) {
    const errMsg =
      payload && typeof payload === 'object' && 'error' in payload
        ? String((payload as { error: unknown }).error)
        : `HTTP ${res.status}`;
    throw new Error(errMsg);
  }
  return payload as T;
}

export async function fetchSnapshot(token?: string): Promise<DashboardSnapshot> {
  const res = await fetch('/api/snapshot', {
    method: 'GET',
    cache: 'no-store',
    headers: buildHeaders(token),
  });
  return parseJsonOrError<DashboardSnapshot>(res);
}

export async function fetchExtendedSnapshot(token?: string): Promise<ConsoleExtendedSnapshot> {
  const res = await fetch('/api/extended-snapshot', {
    method: 'GET',
    cache: 'no-store',
    headers: buildHeaders(token),
  });
  if (res.status === 404) {
    const baseSnapshot = await fetchSnapshot(token);
    return {
      snapshot: baseSnapshot,
      active_alarms: [],
      dashboards: [],
      changelog: [],
      push_subscriptions_count: 0,
      feature_profiles: [],
    };
  }
  return parseJsonOrError<ConsoleExtendedSnapshot>(res);
}

export async function fetchFeatureProfiles(token?: string): Promise<FeatureComparisonProfile[]> {
  const res = await fetch('/api/v1/profiles', {
    method: 'GET',
    cache: 'no-store',
    headers: buildHeaders(token),
  });
  const payload = await parseJsonOrError<FeatureProfilesResponse>(res);
  return Array.isArray(payload.profiles) ? payload.profiles : [];
}

export async function ackAlarm(
  req: AckAlarmRequest,
  token?: string
): Promise<AckAlarmResponse> {
  const res = await fetch('/api/actions/ack-alarm', {
    method: 'POST',
    headers: buildHeaders(token, true),
    body: JSON.stringify(req),
  });
  return parseJsonOrError<AckAlarmResponse>(res);
}

export async function approvePr(
  req: ApprovePrRequest,
  token?: string
): Promise<ApprovePrResponse> {
  const res = await fetch('/api/actions/approve-pr', {
    method: 'POST',
    headers: buildHeaders(token, true),
    body: JSON.stringify(req),
  });
  return parseJsonOrError<ApprovePrResponse>(res);
}

export async function destroyFork(
  req: DestroyForkRequest,
  token?: string
): Promise<DestroyForkResponse> {
  const res = await fetch('/api/actions/destroy-fork', {
    method: 'POST',
    headers: buildHeaders(token, true),
    body: JSON.stringify(req),
  });
  return parseJsonOrError<DestroyForkResponse>(res);
}

export async function fetchVapidPublicKey(token?: string): Promise<VapidPublicKeyResponse> {
  const res = await fetch('/api/push/vapid-public-key', {
    method: 'GET',
    cache: 'no-store',
    headers: buildHeaders(token),
  });
  return parseJsonOrError<VapidPublicKeyResponse>(res);
}

export async function subscribePush(
  req: PushSubscriptionRequest,
  token?: string
): Promise<PushSubscribeResponse> {
  const res = await fetch('/api/push/subscribe', {
    method: 'POST',
    headers: buildHeaders(token, true),
    body: JSON.stringify(req),
  });
  return parseJsonOrError<PushSubscribeResponse>(res);
}

export function urlBase64ToUint8Array(base64Url: string): Uint8Array<ArrayBuffer> {
  const padding = '='.repeat((4 - (base64Url.length % 4)) % 4);
  const base64 = (base64Url + padding).replace(/-/g, '+').replace(/_/g, '/');
  const rawData = atob(base64);
  const buffer = new ArrayBuffer(rawData.length);
  const output = new Uint8Array(buffer);
  for (let i = 0; i < rawData.length; i += 1) {
    output[i] = rawData.charCodeAt(i);
  }
  return output;
}

export function arrayBufferToBase64Url(buf: ArrayBuffer | null): string {
  if (!buf) {
    return '';
  }
  const bytes = new Uint8Array(buf);
  let binary = '';
  for (let i = 0; i < bytes.byteLength; i += 1) {
    binary += String.fromCharCode(bytes[i]);
  }
  return btoa(binary).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
}

export function subscribeLiveEvents(
  onUpdate: () => void,
  onStateChange?: (state: SseConnectionState) => void
): () => void {
  if (typeof EventSource === 'undefined') {
    onStateChange?.('unavailable');
    return () => {};
  }
  try {
    onStateChange?.('connecting');
    const source = new EventSource('/api/v1/events');

    const handleEvent = (ev: MessageEvent) => {
      onStateChange?.('live');
      if (typeof ev.data === 'string' && ev.data.length > 0) {
        try {
          const parsed = JSON.parse(ev.data) as { event_type?: string };
          if (parsed && parsed.event_type === 'connected') {
            return;
          }
        } catch {
          // Non-JSON payload: still trigger snapshot sync.
        }
      }
      onUpdate();
    };

    source.onopen = () => {
      onStateChange?.('live');
    };
    source.onerror = () => {
      onStateChange?.('reconnecting');
    };
    source.addEventListener('makefast', handleEvent);
    source.onmessage = handleEvent;

    return () => {
      source.removeEventListener('makefast', handleEvent);
      source.onopen = null;
      source.onerror = null;
      source.onmessage = null;
      source.close();
    };
  } catch {
    onStateChange?.('unavailable');
    return () => {};
  }
}
