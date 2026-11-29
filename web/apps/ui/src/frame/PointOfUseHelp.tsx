import { useId, useRef, useState } from "react";
import { WORKFLOW_TOPICS, type WorkflowTopicId } from "./workflowHelp";

/**
 * Contextual workflow help disclosed inline at the point of use. Works both inside
 * the app frame and on standalone auth screens, reading strictly from `WORKFLOW_TOPICS`.
 */
export function PointOfUseHelp({ topic: id }: { topic: WorkflowTopicId }) {
  const [open, setOpen] = useState(false);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const panelId = useId();
  const headingId = useId();
  const topic = WORKFLOW_TOPICS[id];
  const close = () => {
    setOpen(false);
    triggerRef.current?.focus();
  };
  return (
    <div className="pp-context-help-wrap">
      <button
        ref={triggerRef}
        type="button"
        className="pp-button"
        aria-expanded={open}
        aria-controls={panelId}
        onClick={() => setOpen((was) => !was)}
      >
        {topic.triggerLabel}
      </button>
      {open && (
        <section id={panelId} aria-labelledby={headingId} className="pp-context-help">
          <h2 id={headingId}>{topic.title}</h2>
          <p>{topic.summary}</p>
          <ul>
            {topic.steps.map((step) => (
              <li key={step}>{step}</li>
            ))}
          </ul>
          <button type="button" className="pp-button" onClick={close}>
            Close help
          </button>
        </section>
      )}
    </div>
  );
}
