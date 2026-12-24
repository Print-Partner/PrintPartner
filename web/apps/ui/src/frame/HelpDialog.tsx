import { useId } from "react";
import { Link } from "react-router";
import { DESTINATIONS } from "./destinations";
import { Dialog } from "./Dialog";
import {
  FIRST_BUILD_STEPS,
  GLOBAL_SHORTCUTS,
  HELP_WORKFLOW_TOPICS,
  SHORTCUT_SCOPE_NOTE,
  WORKFLOW_TOPICS,
} from "./workflowHelp";

/** Shared Help for the header, command palette and keyboard shortcut. */
export function HelpDialog({
  onClose,
  characterKeys,
  setCharacterKeys,
}: {
  onClose: () => void;
  characterKeys: boolean;
  setCharacterKeys: (on: boolean) => void;
}) {
  const ids = {
    destinations: useId(),
    first: useId(),
    plan: useId(),
    workflow: useId(),
    keys: useId(),
  };
  const planTopic = WORKFLOW_TOPICS["draft-accept"];
  return (
    <Dialog title="Help" onClose={onClose}>
      <section aria-labelledby={ids.destinations} className="pp-help-section">
        <h3 id={ids.destinations}>Where to go</h3>
        <dl>
          {DESTINATIONS.map((destination) => (
            <div key={destination.path}>
              <dt>
                <Link to={destination.path} className="pp-link" onClick={onClose}>
                  {destination.label}
                </Link>
              </dt>
              <dd>{destination.help}.</dd>
            </div>
          ))}
        </dl>
      </section>
      <section aria-labelledby={ids.first} className="pp-help-section">
        <h3 id={ids.first}>Your first Build</h3>
        <ol>
          {FIRST_BUILD_STEPS.map((step) => (
            <li key={step}>{step}</li>
          ))}
        </ol>
      </section>
      <section aria-labelledby={ids.plan} className="pp-help-section">
        <h3 id={ids.plan}>{planTopic.title}</h3>
        <ul>
          {planTopic.steps.map((line) => (
            <li key={line}>{line}</li>
          ))}
        </ul>
      </section>
      <section aria-labelledby={ids.workflow} className="pp-help-section">
        <h3 id={ids.workflow}>Workflow</h3>
        {HELP_WORKFLOW_TOPICS.map((topic) => (
          <div key={topic.id} className="pp-help-topic">
            <h4>{topic.title}</h4>
            <p>{topic.summary}</p>
            <ul>
              {topic.steps.map((step) => (
                <li key={step}>{step}</li>
              ))}
            </ul>
          </div>
        ))}
      </section>
      <section aria-labelledby={ids.keys} className="pp-help-section">
        <h3 id={ids.keys}>Keyboard shortcuts</h3>
        <p>{SHORTCUT_SCOPE_NOTE}</p>
        <label className="pp-setting">
          <input
            type="checkbox"
            checked={characterKeys}
            onChange={(e) => setCharacterKeys(e.target.checked)}
          />
          Single-key shortcuts (G sequences, F and ?)
        </label>
        <table className="pp-shortcut-table">
          <thead>
            <tr>
              <th scope="col">Keys</th>
              <th scope="col">Action</th>
            </tr>
          </thead>
          <tbody>
            {GLOBAL_SHORTCUTS.map((s) => (
              <tr key={s.keys}>
                <td>
                  <kbd className="pp-kbd">{s.keys}</kbd>
                </td>
                <td>{s.action}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </section>
      <button type="button" className="pp-button" onClick={onClose}>
        Close
      </button>
    </Dialog>
  );
}
