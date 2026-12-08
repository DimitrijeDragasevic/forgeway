import { Badge, formatBackend, formatBytes } from '../formatters';
import type { ForkHandle } from '../types';
import { LiveForkTopologyGraph } from './TriForkGraph';

interface ForksViewProps {
  forks: ForkHandle[];
  onDestroyFork: (forkId: string) => void;
}

export function ForksView({ forks, onDestroyFork }: ForksViewProps) {
  return (
    <section aria-label="System Forks">
      {forks.length > 0 && <LiveForkTopologyGraph forks={forks} />}
      <div className="section-header">
        <h2 className="section-title">Active Copy-on-Write System Forks</h2>
      </div>
      <div className="table-wrap">
        {forks.length === 0 ? (
          <div className="empty">No active CoW system forks.</div>
        ) : (
          <table>
            <thead>
              <tr>
                <th>Fork ID</th>
                <th>CoW Backend</th>
                <th>Clone Latency</th>
                <th>Delta vs Logical</th>
                <th>DB Port</th>
                <th>Isolation &amp; Masking</th>
                <th>Actions</th>
              </tr>
            </thead>
            <tbody>
              {forks.map((fork) => (
                <tr key={fork.fork_id}>
                  <td className="mono">{fork.fork_id}</td>
                  <td>
                    <Badge label={formatBackend(fork.backend_used)} />
                  </td>
                  <td className="mono">{`${fork.duration_ms} ms`}</td>
                  <td className="mono">
                    {`${formatBytes(fork.physical_delta_bytes)} / ${formatBytes(fork.logical_bytes)}`}
                  </td>
                  <td className="mono">{fork.db_port ?? '-'}</td>
                  <td>
                    <div className="meta-pills">
                      <Badge
                        label={fork.network_sealed ? 'Network Sealed' : 'Unsealed'}
                        tone={fork.network_sealed ? 'ok' : 'err'}
                      />
                      {fork.masking && (
                        <Badge
                          label={`Masked ${fork.masking.fields_masked} fields`}
                          tone="ok"
                        />
                      )}
                    </div>
                  </td>
                  <td>
                    <button
                      type="button"
                      className="btn-danger"
                      onClick={() => onDestroyFork(fork.fork_id)}
                    >
                      Destroy Fork
                    </button>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </div>
    </section>
  );
}
