/** The request a form will send, as the console writes it (`METHOD /path` then the body). */
export function consoleText(method: string, path: string, body?: unknown): string {
  return body === undefined ? `${method} ${path}` : `${method} ${path}\n${JSON.stringify(body, null, 2)}`;
}
