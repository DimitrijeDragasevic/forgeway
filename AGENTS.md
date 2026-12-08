# Makefast Project Rules

## Architecture & Codebase Hygiene
- Always take the optimal, long-term engineering approach rather than quick workarounds.
- Refactoring and evolving architecture or abstractions is encouraged whenever it meaningfully improves maintainability, speed, or efficiency.
- Keep the repository clean: actively remove dead code, obsolete docs, and stale reports or measurement dumps when replacing them. Do not leave legacy clutter behind.

## Testing & Verification Integrity
- **Never** delete, disable, or weaken tests to make a build or check pass.
- **Never** mock out the system under test or fake results to make tests pass; test real execution paths locally.
- For every feature or architectural change, update and strengthen the existing `harness/` alongside the implementation.
- Continuously evolve property-based, differential, and end-to-end tests with the long-term goal of Makefast fully testing Makefast.

## Reporting & Performance Profile Standards
- Every performance and CI report should support baseline vs. modified (with/without feature) comparison.
- Performance profiles must capture hardware context (CPU, RAM, machine specs/power), build and test speeds, and concrete machine-sizing and cost recommendations.

## UI & UX Standards (`ui/`)
- Treat the web dashboard as a flagship enterprise product: maintain a cohesive design system (tokens, typography, spacing, states, and component consistency).
- Prioritize fluid, intuitive UX and clear, scannable visualization of performance profiles, diffs, CI reports, and hardware/cost recommendations.

## Git & Commit Hygiene
- Work in cohesive increments: commit and push after each logical part is fully implemented and passes all relevant tests and harness checks.
- Write concise, natural, human-like commit messages describing what changed and why. Avoid robotic or verbose AI-style templates.
- Never add `Co-Authored-By`, `Generated with`, or any AI attribution trailers in commit messages, PRs, comments, or documentation.
