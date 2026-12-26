import { coach, type Places } from "./coach";
import { film } from "./film";
import { network, type Route } from "./network";
import { show, type Shown } from "./stage";

export function open(kind: "network" | "film" | "coach", host: HTMLElement, value: unknown, failed: () => void): Shown<any> {
  if (kind === "network") return show<Route>(host, h => network(h, value as Route), failed);
  if (kind === "coach") return show<Places>(host, h => coach(h, value as Places), failed);
  return show<number>(host, h => film(h, value as number), failed);
}
