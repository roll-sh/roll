/** What just happened, in the page's own voice: a command it would take (`$ …`), or a sentence. */
export function Said({ children, className = "" }: { children: string; className?: string }) {
  const command = children.startsWith("$ ");
  return (
    <p className={`st-cmd ${className}`} aria-live="polite">
      {command && <b aria-hidden>$ </b>}
      {command ? children.slice(2) : children}
    </p>
  );
}
