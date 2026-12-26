import { useEffect, useState } from 'react';
import { AGENT_TASK_DEMOS, type AgentTaskDemo } from '../data/forgewayData';
import { CopyButton } from './CopyButton';

const MCP_SNIPPET = `{
  "mcpServers": {
    "forgeway": {
      "command": "/usr/local/bin/forgeway",
      "args": ["--root", "/path/to/your-repo", "mcp", "--ui-apps"]
    }
  }
}`;

export function AiMcpAgentDemo() {
  const [taskId, setTaskId] = useState<AgentTaskDemo['id']>('n-plus-one-fix');
  const [visibleSteps, setVisibleSteps] = useState<number>(AGENT_TASK_DEMOS[0].steps.length);
  const [playing, setPlaying] = useState<boolean>(false);

  const task = AGENT_TASK_DEMOS.find((t) => t.id === taskId) ?? AGENT_TASK_DEMOS[0];

  useEffect(() => {
    if (!playing) return;
    if (visibleSteps >= task.steps.length) {
      setPlaying(false);
      return;
    }
    const timer = window.setTimeout(() => {
      setVisibleSteps((n) => n + 1);
    }, 650);
    return () => window.clearTimeout(timer);
  }, [playing, visibleSteps, task.steps.length]);

  const selectTask = (next: AgentTaskDemo) => {
    setTaskId(next.id);
    setVisibleSteps(next.steps.length);
    setPlaying(false);
  };

  const replayLoop = () => {
    setVisibleSteps(1);
    setPlaying(true);
  };

  return (
    <div className="demo-shell" data-testid="demo-ai-mcp">
      <div className="demo-topbar">
        <div>
          <div style={{ fontSize: 12, color: 'var(--text-muted)', marginBottom: 6 }}>
            Native MCP Server &amp; App UI (<span className="mono">forgeway mcp --ui-apps</span> · 12 Verification Oracle
            tools, 25 with <span className="mono">--platform-tools</span>) · Zero network egress &amp; protected branches
            locked
          </div>
          <div className="scenario-pills">
            {AGENT_TASK_DEMOS.map((item) => (
              <button
                key={item.id}
                type="button"
                className={`scenario-btn ${item.id === task.id ? 'active' : ''}`}
                onClick={() => selectTask(item)}
              >
                <span className="pill pill-violet">{item.editor.split(' ')[0]}</span>
                <span>{item.label}</span>
              </button>
            ))}
          </div>
        </div>
        <button type="button" className="btn btn-primary btn-sm" onClick={replayLoop}>
          {playing ? 'Running Loop...' : '▶ Replay Agent Self-Fix'}
        </button>
      </div>

      <div className="demo-body">
        <div className="pr-split-layout">
          <div>
            <div
              style={{
                padding: '12px 14px',
                borderRadius: 'var(--radius-sm)',
                background: 'var(--surface-2)',
                border: '1px solid var(--border-subtle)',
                marginBottom: 14,
                fontSize: 13.5,
              }}
            >
              <span className="pill pill-info" style={{ marginRight: 8 }}>
                Prompt
              </span>
              <strong>{task.prompt}</strong>
            </div>

            <div className="terminal-feed">
              {task.steps.map((step, index) => {
                const isShown = index < visibleSteps;
                return (
                  <div
                    key={`${task.id}-${step.step}`}
                    className={`terminal-step ${step.status} ${isShown ? '' : 'pending'}`}
                  >
                    <div
                      style={{
                        display: 'flex',
                        justifyContent: 'space-between',
                        alignItems: 'center',
                        gap: 10,
                        marginBottom: 6,
                      }}
                    >
                      <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
                        <span
                          className={`pill ${
                            step.status === 'fail'
                              ? 'pill-fail'
                              : step.status === 'ok'
                                ? 'pill-ok'
                                : step.status === 'warn'
                                  ? 'pill-warn'
                                  : 'pill-info'
                          }`}
                        >
                          {step.tool ? `MCP · ${step.tool}` : step.actor}
                        </span>
                        <strong style={{ fontSize: 13.5 }}>{step.headline}</strong>
                      </div>
                      <span className="mono" style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>
                        {step.durationMs} ms
                      </span>
                    </div>
                    <pre className="code-block" style={{ marginTop: 4 }}>
                      {isShown ? step.output : 'Waiting for previous step...'}
                    </pre>
                  </div>
                );
              })}
            </div>
          </div>

          <div className="inspector-panel">
            <div className="panel-heading">
              <span>Wire Into Your AI Editor (30 sec)</span>
              <span className="pill pill-violet">12 Oracle Tools</span>
            </div>
            <p style={{ margin: '0 0 10px', fontSize: 13, color: 'var(--text-secondary)' }}>
              Works with <strong>Antigravity</strong>, <strong>Claude App / Claude Code</strong>,{' '}
              <strong>Codex</strong>, and <strong>Cursor</strong> over stdio (no open network port by default) with the
              interactive 3-tab MCP App UI (<span className="mono">ui://forgeway/console.html</span>). Every agent
              action runs inside macOS Seatbelt or Linux <span className="mono">bubblewrap</span> with host credentials
              and <span className="mono">main</span> pushes hard-blocked.
            </p>
            <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
              <span className="mono" style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>
                mcp.json
              </span>
              <CopyButton text={MCP_SNIPPET} label="Copy MCP config" />
            </div>
            <pre className="code-block" style={{ marginTop: 6 }}>
              {MCP_SNIPPET}
            </pre>

            <div className="meta-kv-grid" style={{ marginTop: 14 }}>
              <div className="meta-kv">
                <div className="meta-kv-label">OS Sandbox</div>
                <div className="meta-kv-val mono">Seatbelt / bubblewrap</div>
              </div>
              <div className="meta-kv">
                <div className="meta-kv-label">Outbound Egress</div>
                <div className="meta-kv-val mono" style={{ color: 'var(--emerald)' }}>
                  Blocked (HTTP 599)
                </div>
              </div>
              <div className="meta-kv">
                <div className="meta-kv-label">Protected Branches</div>
                <div className="meta-kv-val mono">main, prod locked</div>
              </div>
              <div className="meta-kv">
                <div className="meta-kv-label">Proof Artifact</div>
                <div className="meta-kv-val mono">Ed25519 DSSE</div>
              </div>
            </div>
          </div>
        </div>
      </div>
    </div>
  );
}
