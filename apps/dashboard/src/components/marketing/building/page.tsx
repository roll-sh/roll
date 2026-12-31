import { useRef } from "react";
import { Elevator } from "./elevator";
import { Handover } from "./handover";
import { Hero } from "./hero";
import { Kitchen } from "./kitchen";
import { Sandbox } from "./sandbox";
import { Servers } from "./servers";
import { Street } from "./street";
import { Vacancy } from "./vacancy";
import "./building.css";

/**
 * The agents page: a building at night with an agent in every window. You go down through it floor
 * by floor, each one thing roll does with agents that you can try (docs/marketing.md, "The agents page").
 */
export function AgentsBuilding() {
  const building = useRef<HTMLDivElement>(null);
  const shaft = useRef<HTMLDivElement>(null);
  return (
    <div className="agents-building">
      <div ref={building} className="ab-building">
        <Hero building={building} shaft={shaft} />
        <Kitchen />
        <Servers />
        <Sandbox />
        <Elevator shaft={shaft} />
      </div>
      <Handover />
      <Street />
      <Vacancy />
    </div>
  );
}
