import { useEffect, useRef, useState } from "react";
import far1 from "./pictures/far-1344.avif";
import far2 from "./pictures/far-1920.avif";
import far3 from "./pictures/far-2688.avif";
import near1 from "./pictures/near-1344.avif";
import near2 from "./pictures/near-1920.avif";
import near3 from "./pictures/near-2688.avif";
import coach1 from "./pictures/coach-1344.avif";
import coach2 from "./pictures/coach-1920.avif";
import coach3 from "./pictures/coach-2688.avif";

/* The opening film. Scrolling moves the camera from a wide view up to the nose, through the
   windscreen, and down the coach. Places in a picture run from 0 to 1 across and down. */
type Spot = readonly [number, number];
const set = (small: string, middle: string, large: string) => ({ src: middle, srcSet: `${small} 1344w, ${middle} 1920w, ${large} 2688w`, sizes: "(max-aspect-ratio: 1) 64vh, max(100vw, 178vh)" });
const FAR = set(far1, far2, far3), NEAR = set(near1, near2, near3), COACH = set(coach1, coach2, coach3);
/** Lays the wide picture over the close one so that both noses match: across, then down. Fitted from 16 points on the train. */
const MATCH = [2.063, -.0398, -.8841, .1486, 1.7882, -.7336] as const;
const GLASS: Spot = [.575, .316], NOSE: Spot = [.615, .47], DOOR: Spot = [.35, .46];
const CLOSE = 1.15, THROUGH = 9;

const part = (from: number, to: number, now: number) => Math.min(1, Math.max(0, (now - from) / (to - from)));
const ease = (t: number) => t * t * (3 - 2 * t);
const mix = (a: number, b: number, t: number) => a + (b - a) * t;

export function Film({ onFail }: { onFail: () => void }) {
  const host = useRef<HTMLDivElement>(null);
  // The first picture is the page. The others wait until it has arrived.
  const [rest, setRest] = useState(false);
  useEffect(() => {
    const view = host.current!, film = view.closest<HTMLElement>(".film")!, run = film.querySelector<HTMLElement>(".film-run")!;
    const [inside, wide, glass, body] = [...view.children] as HTMLImageElement[];
    const at = () => Math.min(1, Math.max(0, -film.getBoundingClientRect().top / run.offsetHeight));
    let now = at(), frame = 0, before = 0;

    const draw = () => {
      const w = view.clientWidth, h = view.clientHeight, W = wide!.offsetWidth, H = wide!.offsetHeight;
      const put = (image: HTMLElement, m: readonly number[], x: number, y: number, zoom: number) => {
        const [a, b, c, d, e, f] = m as [number, number, number, number, number, number];
        image.style.transform = `matrix(${a * zoom}, ${d * zoom * H / W}, ${b * zoom * W / H}, ${e * zoom}, ${x + c * zoom * W}, ${y + f * zoom * H})`;
      };
      // Where a picture must start so that `spot` is in the middle and no edge shows.
      const start = ([x, y]: Spot, zoom: number): Spot => [Math.min(0, Math.max(w - W * zoom, w / 2 - x * W * zoom)), Math.min(0, Math.max(h - H * zoom, h / 2 - y * H * zoom))];

      const nearer = ease(part(0, .34, now)), inwards = ease(part(.3, .66, now));
      const zoom = mix(1, CLOSE, nearer) * (THROUGH / CLOSE) ** inwards, aim = ease(part(.3, .46, now));
      const [x, y] = start([mix(mix(.7, NOSE[0], nearer), GLASS[0], aim), mix(mix(.5, NOSE[1], nearer), GLASS[1], aim)], zoom);
      // The wide picture stretches until its train lies on the close one, and the close one follows the same path from behind.
      const [a, b, c, d, e, f] = MATCH.map((value, i) => mix(i % 4 ? 0 : 1, value, nearer)) as [number, number, number, number, number, number];
      put(wide!, [a, b, c, d, e, f], x, y, zoom);
      const [A, B, C, D, E, F] = MATCH, det = A * E - B * D;
      const p = (a * E - b * D) / det, q = (b * A - a * B) / det, r = (d * E - e * D) / det, s = (e * A - d * B) / det;
      for (const image of [glass!, body!]) put(image, [p, q, c - p * C - q * F, r, s, f - r * C - s * F], x, y, zoom);

      // The close train appears at the nose first and spreads outwards, with soft edges.
      const open = part(.1, .3, now), clear = part(.36, .47, now), gone = part(.56, .65, now);
      glass!.style.setProperty("--open", `${mix(-30, 130, open)}%`);
      glass!.style.setProperty("--edge", `${14 * (1 - part(.24, .34, now))}%`);
      glass!.classList.toggle("opening", nearer < 1);
      glass!.style.opacity = String(1 - clear);
      body!.style.opacity = String(1 - gone);
      const show = (image: HTMLElement, visible: boolean) => { image.style.visibility = visible ? "visible" : "hidden"; };
      show(wide!, nearer < 1);
      show(glass!, open > 0 && clear < 1);
      show(body!, clear > 0 && gone < 1);
      show(inside!, clear > 0);

      // The coach grows with the windscreen until it fills the screen. Then the camera walks down the aisle.
      const size = Math.min(1, .42 * zoom), walk = size * mix(1, 1.2, ease(part(.52, 1, now))), settle = ease(part(1.2, 2.38, zoom));
      const [endX, endY] = start(DOOR, Math.max(1, walk));
      put(inside!, [1, 0, 0, 0, 1, 0], mix(x + GLASS[0] * W * zoom - .42 * W * walk, endX, settle), mix(y + GLASS[1] * H * zoom - .45 * H * walk, endY, settle), walk);
      film.style.setProperty("--at", String(now));
    };
    // The camera follows the scroll with a little weight, and rests when it has caught up.
    const step = (time: number) => {
      const goal = at(), seconds = Math.min(.05, (time - before) / 1000);
      before = time;
      now = Math.abs(goal - now) < .0004 ? goal : now + (goal - now) * (1 - Math.exp(-seconds * 9));
      draw();
      frame = now === goal ? 0 : requestAnimationFrame(step);
    };
    const follow = () => { if (!frame) { before = performance.now(); frame = requestAnimationFrame(step); } };
    const sized = new ResizeObserver(draw);
    sized.observe(view);
    addEventListener("scroll", follow, { passive: true });
    return () => { sized.disconnect(); cancelAnimationFrame(frame); removeEventListener("scroll", follow); };
  }, []);
  const later = (picture: typeof FAR) => rest ? { ...picture, onError: onFail } : {};
  return <div ref={host} className="film-view" aria-hidden="true">
    <img {...later(COACH)} alt="" />
    <img {...FAR} alt="" fetchPriority="high" onLoad={() => setRest(true)} onError={onFail} />
    <img {...later(NEAR)} alt="" className="near" />
    <img {...later(NEAR)} alt="" className="shell" />
  </div>;
}
