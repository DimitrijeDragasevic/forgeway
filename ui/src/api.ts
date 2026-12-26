import type {
  AutoMeasureRequest,
  AutoMeasureResponse,
  ConsoleExtendedSnapshot,
  DashboardSnapshot,
  DestroyForkRequest,
  DestroyForkResponse,
  ExportProfileTestsRequest,
  ExportProfileTestsResponse,
  SseConnectionState,
  TestReplayRequest,
  TestReplayResult,
  TestSourceInspection,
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

async function fetchSnapshot(token?: string): Promise<DashboardSnapshot> {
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
      pr_approvals: [],
      push_subscriptions_count: 0,
      feature_profiles: [],
    };
  }
  return parseJsonOrError<ConsoleExtendedSnapshot>(res);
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

export async function fetchTestSource(
  params: { testId: string; testName: string },
  bearerToken?: string
): Promise<TestSourceInspection> {
  const qs = new URLSearchParams({
    test_id: params.testId,
    test_name: params.testName,
  });
  const res = await fetch(`/api/v1/tests/source?${qs.toString()}`, {
    method: 'GET',
    cache: 'no-store',
    headers: buildHeaders(bearerToken),
  });
  return parseJsonOrError<TestSourceInspection>(res);
}

export async function replayTestOnFork(
  req: TestReplayRequest,
  bearerToken?: string
): Promise<TestReplayResult> {
  const res = await fetch('/api/v1/tests/replay', {
    method: 'POST',
    headers: buildHeaders(bearerToken, true),
    body: JSON.stringify(req),
  });
  return parseJsonOrError<TestReplayResult>(res);
}

export async function runAutoMeasure(
  req: AutoMeasureRequest,
  bearerToken?: string
): Promise<AutoMeasureResponse> {
  const res = await fetch('/api/v1/profiles/auto-measure', {
    method: 'POST',
    headers: buildHeaders(bearerToken, true),
    body: JSON.stringify(req),
  });
  return parseJsonOrError<AutoMeasureResponse>(res);
}

export async function exportProfileTests(
  req: ExportProfileTestsRequest,
  bearerToken?: string
): Promise<ExportProfileTestsResponse> {
  const res = await fetch('/api/v1/profiles/export-tests', {
    method: 'POST',
    headers: buildHeaders(bearerToken, true),
    body: JSON.stringify(req),
  });
  return parseJsonOrError<ExportProfileTestsResponse>(res);
}

function handleSsePayload(
  rawData: string,
  onUpdate: () => void,
  onStateChange?: (state: SseConnectionState) => void
): void {
  onStateChange?.('live');
  if (rawData.length > 0) {
    try {
      const parsed = JSON.parse(rawData) as { event_type?: string };
      if (parsed && parsed.event_type === 'connected') {
        return;
      }
    } catch {
      // Non-JSON payload: still trigger snapshot sync.
    }
  }
  onUpdate();
}

function dispatchSseFrame(
  rawFrame: string,
  onUpdate: () => void,
  onStateChange?: (state: SseConnectionState) => void
): void {
  const lines = rawFrame.split(/\r?\n/);
  const dataLines: string[] = [];
  for (const line of lines) {
    if (line.length === 0 || line.startsWith(':')) {
      continue;
    }
    if (line.startsWith('data:')) {
      dataLines.push(line.slice(5).replace(/^ /, ''));
    }
  }
  if (dataLines.length > 0) {
    handleSsePayload(dataLines.join('\n'), onUpdate, onStateChange);
  }
}

function subscribeAuthenticatedSse(
  token: string,
  onUpdate: () => void,
  onStateChange?: (state: SseConnectionState) => void
): () => void {
  let closed = false;
  let backoffMs = 1000;
  let retryTimer: number | null = null;
  let controller: AbortController | null = null;

  const scheduleReconnect = () => {
    if (closed) return;
    onStateChange?.('reconnecting');
    const delay = backoffMs;
    backoffMs = Math.min(backoffMs * 2, 10000);
    retryTimer = window.setTimeout(() => {
      retryTimer = null;
      void connect();
    }, delay);
  };

  const connect = async () => {
    if (closed) return;
    controller = new AbortController();
    onStateChange?.('connecting');
    try {
      const headers = buildHeaders(token);
      headers['Accept'] = 'text/event-stream';
      const res = await fetch('/api/v1/events', {
        method: 'GET',
        cache: 'no-store',
        headers,
        signal: controller.signal,
      });

      if (closed) return;

      if (!res.ok) {
        if (res.status === 401 || res.status === 403) {
          onStateChange?.('unavailable');
          return;
        }
        scheduleReconnect();
        return;
      }

      backoffMs = 1000;
      onStateChange?.('live');

      const body = res.body;
      if (!body || typeof body.getReader !== 'function') {
        const text = await res.text();
        if (closed) return;
        const frames = text.split(/\r?\n\r?\n/);
        for (const frame of frames) {
          if (frame.trim().length > 0) {
            dispatchSseFrame(frame, onUpdate, onStateChange);
          }
        }
        return;
      }

      const reader = body.getReader();
      const decoder = new TextDecoder();
      let buffer = '';

      while (!closed) {
        const { done, value } = await reader.read();
        if (done) {
          break;
        }
        buffer += decoder.decode(value, { stream: true });
        const parts = buffer.split(/\r?\n\r?\n/);
        buffer = parts.pop() ?? '';
        for (const frame of parts) {
          if (frame.trim().length > 0) {
            dispatchSseFrame(frame, onUpdate, onStateChange);
          }
        }
      }

      if (!closed && buffer.trim().length > 0) {
        dispatchSseFrame(buffer, onUpdate, onStateChange);
      }

      if (!closed) {
        scheduleReconnect();
      }
    } catch {
      if (!closed) {
        scheduleReconnect();
      }
    }
  };

  void connect();

  return () => {
    closed = true;
    if (retryTimer !== null) {
      window.clearTimeout(retryTimer);
      retryTimer = null;
    }
    if (controller) {
      controller.abort();
      controller = null;
    }
  };
}

export function subscribeLiveEvents(
  onUpdate: () => void,
  onStateChange?: (state: SseConnectionState) => void,
  token?: string
): () => void {
  const trimmedToken = (token ?? '').trim();
  if (trimmedToken.length > 0 && typeof fetch === 'function') {
    return subscribeAuthenticatedSse(trimmedToken, onUpdate, onStateChange);
  }

  if (typeof EventSource === 'undefined') {
    onStateChange?.('unavailable');
    return () => {};
  }
  try {
    onStateChange?.('connecting');
    const source = new EventSource('/api/v1/events');

    const handleEvent = (ev: MessageEvent) => {
      handleSsePayload(typeof ev.data === 'string' ? ev.data : '', onUpdate, onStateChange);
    };

    let consecutiveErrors = 0;
    source.onopen = () => {
      consecutiveErrors = 0;
      onStateChange?.('live');
    };
    source.onerror = () => {
      consecutiveErrors += 1;
      if (source.readyState === EventSource.CLOSED || consecutiveErrors >= 3) {
        source.close();
        onStateChange?.('unavailable');
      } else {
        onStateChange?.('reconnecting');
      }
    };
    source.addEventListener('forgeway', handleEvent);
    source.onmessage = handleEvent;

    return () => {
      source.removeEventListener('forgeway', handleEvent);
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
