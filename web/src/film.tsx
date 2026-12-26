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
import seat1 from "./pictures/window-1344.avif";
import seat2 from "./pictures/window-1920.avif";
import seat3 from "./pictures/window-2688.avif";

/* The opening film. Scrolling moves the camera from a wide view up to the nose, through the
   windscreen, into the coach, and round to a window seat. Places in a picture run from 0 to 1 across and down. */
type Spot = readonly [number, number];
/** Three rows of three. It moves, stretches and tilts a picture. */
type Move = readonly number[];
const set = (small: string, middle: string, large: string) => ({ src: middle, srcSet: `${small} 1344w, ${middle} 1920w, ${large} 2688w`, sizes: "(max-aspect-ratio: 1) 64vh, max(100vw, 178vh)" });
const FAR = set(far1, far2, far3), NEAR = set(near1, near2, near3), COACH = set(coach1, coach2, coach3), SEAT = set(seat1, seat2, seat3);
/** Lays the wide picture over the close one so that both noses match. Fitted from 16 points on the train. */
const TO_NOSE: Move = [2.063, -.0398, -.8841, .1486, 1.7882, -.7336, 0, 0, 1];
/** Turns the coach until its big window lies on the one beside the seat. Fitted from the frame, the pillar and the headrest. */
const TO_WINDOW: Move = [.5853, -.1537, -.1815, -.4845, .6146, .2527, -.5891, -.1909, 1];
const GLASS: Spot = [.575, .316], NOSE: Spot = [.615, .47], DOOR: Spot = [.35, .46];
const CLOSE = 1.15, THROUGH = 9;

const part = (from: number, to: number, now: number) => Math.min(1, Math.max(0, (now - from) / (to - from)));
const ease = (t: number) => t * t * (3 - 2 * t);
const mix = (a: number, b: number, t: number) => a + (b - a) * t;
/** The first part of a move. */
const partly = (move: Move, t: number): Move => move.map((value, i) => mix(i % 4 ? 0 : 1, value, t));
const join = (a: Move, b: Move): Move => a.map((_, i) => { const r = i - i % 3, c = i % 3; return a[r]! * b[c]! + a[r + 1]! * b[c + 3]! + a[r + 2]! * b[c + 6]!; });
const undo = (m: Move): Move => {
  const [a, b, c, d, e, f, g, h, i] = m as [number, number, number, number, number, number, number, number, number];
  const size = a * (e * i - f * h) - b * (d * i - f * g) + c * (d * h - e * g);
  return [e * i - f * h, c * h - b * i, b * f - c * e, f * g - d * i, a * i - c * g, c * d - a * f, d * h - e * g, b * g - a * h, a * e - b * d].map(value => value / size);
};
const FROM_NOSE = undo(TO_NOSE), FROM_WINDOW = undo(TO_WINDOW);

export function Film({ onFail }: { onFail: () => void }) {
  const host = useRef<HTMLDivElement>(null);
  // The first picture is the page. The others wait until it has arrived.
  const [rest, setRest] = useState(false);
  useEffect(() => {
    const view = host.current!, film = view.closest<HTMLElement>(".film")!, run = film.querySelector<HTMLElement>(".film-run")!;
    const [inside, seat, wide, glass, body] = [...view.children] as HTMLImageElement[];
    const at = () => Math.min(1, Math.max(0, -film.getBoundingClientRect().top / run.offsetHeight));
    let now = at(), frame = 0, before = 0;

    const draw = () => {
      const w = view.clientWidth, h = view.clientHeight, W = wide!.offsetWidth, H = wide!.offsetHeight;
      const put = (image: HTMLElement, move: Move, x: number, y: number, zoom: number) => {
        const [a, b, c, d, e, f, g, i, j] = join(join([zoom * W, 0, x, 0, zoom * H, y, 0, 0, 1], move), [1 / W, 0, 0, 0, 1 / H, 0, 0, 0, 1]);
        image.style.transform = `matrix3d(${[a, d, 0, g, b, e, 0, i, 0, 0, 1, 0, c, f, 0, j].join()})`;
      };
      // Where a picture must start so that `spot` is in the middle and no edge shows.
      const start = ([x, y]: Spot, zoom: number): Spot => [Math.min(0, Math.max(w - W * zoom, w / 2 - x * W * zoom)), Math.min(0, Math.max(h - H * zoom, h / 2 - y * H * zoom))];
      const show = (image: HTMLElement, visible: boolean) => { image.style.visibility = visible ? "visible" : "hidden"; };
      // The next picture appears around the place that matches best and spreads outwards, with soft edges.
      const reveal = (image: HTMLElement, open: number, soft: number) => {
        image.style.setProperty("--open", `${mix(-30, 130, open)}%`);
        image.style.setProperty("--edge", `${14 * soft}%`);
        image.classList.toggle("opening", open < 1 || soft > 0);
      };

      const nearer = ease(part(0, .23, now)), inwards = ease(part(.21, .46, now));
      const zoom = mix(1, CLOSE, nearer) * (THROUGH / CLOSE) ** inwards, aim = ease(part(.21, .32, now));
      const [x, y] = start([mix(mix(.7, NOSE[0], nearer), GLASS[0], aim), mix(mix(.5, NOSE[1], nearer), GLASS[1], aim)], zoom);
      // The wide picture stretches until its train lies on the close one, and the close one follows the same path from behind.
      const approach = partly(TO_NOSE, nearer), open = part(.07, .21, now), clear = part(.25, .32, now), gone = part(.38, .45, now);
      put(wide!, approach, x, y, zoom);
      for (const image of [glass!, body!]) put(image, join(approach, FROM_NOSE), x, y, zoom);
      reveal(glass!, open, 1 - part(.165, .23, now));
      glass!.style.opacity = String(1 - clear);
      body!.style.opacity = String(1 - gone);
      show(wide!, nearer < 1);
      show(glass!, open > 0 && clear < 1);
      show(body!, clear > 0 && gone < 1);

      // The coach grows with the windscreen until it fills the screen. Then the passenger turns to the window and sits down.
      const turn = ease(part(.45, .73, now)), seen = part(.35, .85, turn);
      const size = Math.min(1, .42 * zoom), walk = size * (mix(mix(1, 1.14, ease(part(.35, .47, now))), 1.1, turn) + .14 * Math.sin(Math.PI * turn));
      const settle = ease(part(1.2, 2.38, zoom)), end: Spot = w < h ? [.44, .5] : [.54, .5];
      const [endX, endY] = start([mix(DOOR[0], end[0], turn), mix(DOOR[1], end[1], turn)], Math.max(1, walk));
      const left = mix(x + GLASS[0] * W * zoom - .42 * W * walk, endX, settle), top = mix(y + GLASS[1] * H * zoom - .45 * H * walk, endY, settle);
      const turned = partly(TO_WINDOW, turn);
      put(inside!, turned, left, top, walk);
      put(seat!, join(turned, FROM_WINDOW), left, top, walk);
      reveal(seat!, seen, 1 - part(.7, .97, turn));
      show(inside!, clear > 0 && turn < 1);
      show(seat!, seen > 0);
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
    <img {...later(SEAT)} alt="" className="seat" />
    <img {...FAR} alt="" className="first" fetchPriority="high" onLoad={() => setRest(true)} onError={onFail} />
    <img {...later(NEAR)} alt="" />
    <img {...later(NEAR)} alt="" className="shell" />
  </div>;
}
