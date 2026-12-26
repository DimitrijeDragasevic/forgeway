import { fireEvent, render, screen, within } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { App } from '../App';

describe('Forgeway Landing Page & Interactive Demos', () => {
  it('renders above-the-fold clarity headline, real benchmark proof, and copyable CLI', () => {
    render(<App />);
    expect(
      screen.getByRole('heading', { name: /Git branches for your running app and database/i })
    ).toBeInTheDocument();
    expect(screen.getAllByText(/33 ms/i).length).toBeGreaterThan(0);
    expect(screen.getAllByText(/1,832× faster/i).length).toBeGreaterThanOrEqual(2);
  });

  it('switches PR scenarios, inspects spans, and verifies Ed25519 receipts in Demo 1', () => {
    render(<App />);
    const demo = screen.getByTestId('demo-pr-waterfall');
    expect(demo).toBeInTheDocument();

    // Switch to DDL Table Lock PR #421
    fireEvent.click(screen.getByRole('tab', { name: /PR #421/i }));
    expect(within(demo).getByText(/Add non-null tax_jurisdiction column to orders table/i)).toBeInTheDocument();
    expect(within(demo).getAllByText(/1,420 ms/i).length).toBeGreaterThanOrEqual(1);

    // Verify Ed25519 receipt
    fireEvent.click(within(demo).getByRole('button', { name: /Verify Ed25519 Receipt/i }));
    expect(within(demo).getByRole('status')).toHaveTextContent(/Offline Ed25519 verification valid/i);
  });

  it('switches to Demo 2 (Fork Race Simulator) and updates metrics on DB size and backend changes', () => {
    render(<App />);
    fireEvent.click(screen.getByRole('tab', { name: /33 ms CoW Fork Race/i }));
    const raceDemo = screen.getByTestId('demo-fork-race');
    expect(raceDemo).toBeInTheDocument();

    // Default 10 GB (measured) must match the empirical 60.7 s / 33 ms / 1,832× benchmark
    expect(within(raceDemo).getByText(/10 GB \(measured\)/i)).toBeInTheDocument();
    expect(within(raceDemo).getAllByText(/60\.7 s/i).length).toBeGreaterThanOrEqual(2);
    expect(within(raceDemo).getAllByText(/33 ms/i).length).toBeGreaterThanOrEqual(2);
    expect(within(raceDemo).getByText(/1,832×/i)).toBeInTheDocument();

    const dbSlider = screen.getByLabelText(/PostgreSQL Database Size/i);
    // Regression guard: 89 GB (539,785 ms) must carry cleanly to "9m" instead of "8m 60s"
    fireEvent.change(dbSlider, { target: { value: '89' } });
    expect(within(raceDemo).queryByText(/60s/i)).not.toBeInTheDocument();

    fireEvent.change(dbSlider, { target: { value: '100' } });
    expect(screen.getByText(/100 GB copied/i)).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: /AWS Aurora Fast Clone/i }));
    expect(screen.getByText(/forgeway fork aurora-clone/i)).toBeInTheDocument();
  });

  it('switches to Demo 3 (1% FK Subsetter & PII Scrubber) and toggles raw vs masked PII', () => {
    render(<App />);
    fireEvent.click(screen.getByRole('tab', { name: /1% FK Subsetter & PII Scrubber/i }));
    expect(screen.getByTestId('demo-subset-scrubber')).toBeInTheDocument();

    expect(screen.getByText(/user_90218@masked.forgeway.local/i)).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: /PII Masking: ON/i }));
    expect(screen.getByText(/sarah\.chen@acmecorp\.io/i)).toBeInTheDocument();
  });

  it('switches to Demo 4 (AI MCP Agent Loop) and switches agent workflows', () => {
    render(<App />);
    fireEvent.click(screen.getByRole('tab', { name: /AI Agent MCP Self-Fix Loop/i }));
    const mcpDemo = screen.getByTestId('demo-ai-mcp');
    expect(mcpDemo).toBeInTheDocument();
    expect(mcpDemo).toHaveTextContent(/12 Verification Oracle/i);
    expect(mcpDemo).toHaveTextContent(/25 with/i);
    expect(mcpDemo).toHaveTextContent(/--ui-apps/i);
    expect(mcpDemo).not.toHaveTextContent(/10 Oracle Tools/i);

    fireEvent.click(screen.getByRole('button', { name: /Zero-Downtime Postgres Migration/i }));
    expect(screen.getByText(/ACCESS EXCLUSIVE lock held 1,420 ms/i)).toBeInTheDocument();
  });

  it('toggles dark/light theme and quickstart code tabs', () => {
    render(<App />);
    expect(document.documentElement.getAttribute('data-theme')).toBe('dark');
    fireEvent.click(screen.getByRole('button', { name: /Switch to light theme/i }));
    expect(document.documentElement.getAttribute('data-theme')).toBe('light');

    fireEvent.click(screen.getByRole('tab', { name: /GitHub Actions/i }));
    expect(screen.getByText(/Forgeway Dual-Fork Proof & A\/B Profile/i)).toBeInTheDocument();
    expect(screen.getByText(/DimitrijeDragasevic\/forgeway@v1/i)).toBeInTheDocument();

    fireEvent.click(screen.getByRole('tab', { name: /Antigravity \/ Claude \/ Codex MCP/i }));
    expect(screen.getByText(/verify_properties/i)).toBeInTheDocument();
    expect(screen.getByText(/verify_diff_mutations/i)).toBeInTheDocument();
    expect(screen.getByText(/12 focused Verification Oracle tools/i)).toBeInTheDocument();
  });

  it('exposes real external links to GitHub, docs, releases, and Apache-2.0 license', () => {
    render(<App />);
    const githubLinks = screen.getAllByRole('link', { name: /GitHub/i });
    expect(githubLinks.length).toBeGreaterThanOrEqual(2);
    for (const link of githubLinks) {
      expect(link).toHaveAttribute('href', 'https://github.com/DimitrijeDragasevic/forgeway');
    }
    expect(screen.getByRole('link', { name: /^Docs$/i })).toHaveAttribute(
      'href',
      'https://github.com/DimitrijeDragasevic/forgeway/tree/main/docs'
    );
    expect(screen.getByRole('link', { name: /^Releases$/i })).toHaveAttribute(
      'href',
      'https://github.com/DimitrijeDragasevic/forgeway/releases'
    );
    expect(screen.getByRole('link', { name: /^Apache-2\.0$/i })).toHaveAttribute(
      'href',
      'https://github.com/DimitrijeDragasevic/forgeway/blob/main/LICENSE'
    );
  });
});
