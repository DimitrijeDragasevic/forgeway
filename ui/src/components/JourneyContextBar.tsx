import type { JourneyHistoryEntry } from '../navigation';

interface JourneyContextBarProps {
  previousEntry: JourneyHistoryEntry | null;
  activeReason: string | null;
  onGoBack: () => void;
  onDismissReason: () => void;
}

export function JourneyContextBar({
  previousEntry,
  activeReason,
  onGoBack,
  onDismissReason,
}: JourneyContextBarProps) {
  if (!previousEntry && !activeReason) {
    return null;
  }

  return (
    <div className="journey-context-bar" data-testid="journey-context-bar">
      <div className="journey-context-left">
        {previousEntry && (
          <button
            type="button"
            className="btn-ghost-sm journey-back-btn"
            onClick={onGoBack}
          >
            {`← Back to ${previousEntry.label}`}
          </button>
        )}
        {activeReason && (
          <span className="journey-reason-pill mono" data-testid="journey-reason">
            {activeReason}
          </span>
        )}
      </div>
      {activeReason && (
        <button
          type="button"
          className="btn-ghost-sm"
          onClick={onDismissReason}
          aria-label="Clear journey context"
        >
          Dismiss
        </button>
      )}
    </div>
  );
}
