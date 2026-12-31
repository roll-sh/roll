/** What the bots change: a title, and the lines it adds and removes. */
export const CHANGES: readonly (readonly [title: string, lines: string])[] = [
  ["Fix the login redirect", "+18 −4"],
  ["Cache the pricing table", "+77 −12"],
  ["Add pages to the orders list", "+142 −9"],
  ["Retry failed webhooks", "+54 −8"],
  ["Delete the old cart", "+2 −96"],
  ["Export orders as CSV", "+88 −15"],
  ["Trim the Docker image", "+9 −31"],
  ["Limit searches per minute", "+61 −2"],
  ["Sign the webhooks", "+41 −3"],
  ["Move sessions to Redis", "+120 −58"],
  ["Find exact titles first", "+15 −4"],
  ["Send invoices in batches", "+93 −21"],
  ["Index orders by customer", "+29 −0"],
  ["Fix a typo", "+1 −1"],
  ["Add a health check", "+22 −0"],
  ["Rotate the signing key", "+37 −12"],
];
