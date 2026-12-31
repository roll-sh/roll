import { Hero } from "./hero";
import { Lines } from "./lines";
import { Mirror } from "./mirror";
import { Review } from "./review";
import { Second } from "./second";
import { StillGit } from "./still-git";
import "./code-page.css";

/**
 * roll code's page: the headline is main, and what the agents push lands on it. Each scene after it
 * is one thing roll code does, and you do it there (docs/marketing.md, "The code page").
 */
export function CodePage() {
  return (
    <div className="code-page">
      <Hero />
      <Second />
      <Lines />
      <Review />
      <Mirror />
      <StillGit />
    </div>
  );
}
