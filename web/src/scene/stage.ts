import { NeutralToneMapping, BackSide, Color, type Material, Mesh, MeshBasicMaterial, type Object3D, PCFShadowMap, PerspectiveCamera, PMREMGenerator, Scene,
  SphereGeometry, type Texture, Vector3, WebGLRenderer } from "three";

/** One 3D picture. It says when it has stopped moving, so an idle page costs nothing. */
export interface View {
  scene: Scene;
  camera: PerspectiveCamera;
  /** Text stays HTML, so it is always sharp. */
  labels?: { element: HTMLElement; at: Vector3 }[];
  /** Move on by some seconds. Returns false once nothing is moving. */
  step(seconds: number): boolean;
  /** Jump to the last moment, for people who prefer no motion and for slow computers. */
  finish(): void;
  resize(width: number, height: number): void;
  turn?(x: number, y: number): void;
}

interface Engine { renderer: WebGLRenderer; sky: Texture }
/** Browsers allow few 3D canvases, so a page that closes its picture leaves the canvas for the next one. */
const idle: Engine[] = [];
function open(): Engine {
  const ready = idle.pop();
  if (ready) return ready;
  const renderer = new WebGLRenderer({ antialias: true, alpha: true });
  renderer.toneMapping = NeutralToneMapping;
  renderer.toneMappingExposure = 1;
  renderer.shadowMap.enabled = true;
  renderer.shadowMap.type = PCFShadowMap;
  // A plain evening sky with a bright band, for reflections on paint and glass.
  const room = new Scene();
  const shell = (radius: number, color: string, from: number, height: number) => room.add(new Mesh(
    new SphereGeometry(radius, 24, 12, 0, 7, from, height), new MeshBasicMaterial({ color: new Color(color), side: BackSide })));
  shell(10, "#6f9fdc", 0, 1.2);
  shell(10, "#e8f1ff", 1.2, .28);
  shell(10, "#1c3557", 1.48, 1.7);
  const maker = new PMREMGenerator(renderer);
  const sky = maker.fromScene(room, .07).texture;
  maker.dispose();
  return { renderer, sky };
}

export interface Shown<T> { change(next: T): void; close(): void }

export function show<T>(host: HTMLElement, make: (host: HTMLElement) => View & { change(next: T): void }, failed: () => void): Shown<T> {
  const engine = open(), { renderer, sky } = engine;
  const canvas = renderer.domElement;
  const view = make(host);
  view.scene.environment = sky;
  const still = matchMedia("(prefers-reduced-motion: reduce)");
  let frame = 0, last = 0, seen = true, slow = 0, sharp = Math.min(devicePixelRatio || 1, 2), size = [0, 0] as [number, number];

  const paint = () => {
    renderer.render(view.scene, view.camera);
    const point = new Vector3(), placed: { x: number; y: number; half: number }[] = [];
    for (const { element, at } of view.labels ?? []) {
      point.copy(at).project(view.camera);
      const half = element.offsetWidth / 2 + 4, high = element.offsetHeight + 4;
      const x = between(half, (point.x + 1) / 2 * size[0], size[0] - half);
      let y = between(high, (1 - point.y) / 2 * size[1], size[1]);
      // People who sit together would have their names on top of each other.
      for (const other of placed) if (Math.abs(other.x - x) < other.half + half && Math.abs(other.y - y) < high) y = other.y + (other.y > high * 2 ? -high : high);
      placed.push({ x, y, half });
      element.style.transform = `translate(${x}px, ${y}px) translate(-50%, -100%)`;
    }
  };
  const tick = (now: number) => {
    frame = 0;
    const seconds = last ? Math.min((now - last) / 1000, .1) : 0;
    // Without a graphics chip each frame is slow. Draw fewer dots, then stop moving.
    slow = now - last > 55 && last ? slow + 1 : Math.max(0, slow - 1);
    last = now;
    if (slow > 6) {
      slow = 0;
      if (sharp > .75) { sharp = sharp > 1 ? 1 : .75; fit(); } else view.finish();
    }
    const moving = view.step(seconds);
    paint();
    // `fit` may have asked for the next frame already, and two at once would never both stop.
    if (moving && seen && !document.hidden) wake(); else last = 0;
  };
  const wake = () => { if (!frame && seen && !document.hidden) frame = requestAnimationFrame(tick); };
  const fit = () => {
    size = [host.clientWidth, host.clientHeight];
    if (!size[0] || !size[1]) return;
    renderer.setPixelRatio(sharp);
    renderer.setSize(size[0], size[1], false);
    view.camera.aspect = size[0] / size[1];
    view.resize(size[0], size[1]);
    view.camera.updateProjectionMatrix();
    wake();
  };
  const sized = new ResizeObserver(fit);
  const visible = new IntersectionObserver(([entry]) => { seen = entry!.isIntersecting; wake(); });
  let held: [number, number] | null = null;
  const down = (e: PointerEvent) => { held = [e.clientX, e.clientY]; canvas.setPointerCapture(e.pointerId); };
  const move = (e: PointerEvent) => {
    if (!held) return;
    view.turn!(e.clientX - held[0], e.clientY - held[1]);
    held = [e.clientX, e.clientY];
    wake();
  };
  const up = () => { held = null; };
  let broken = false;
  const lost = () => { broken = true; close(); failed(); };
  const close = () => {
    cancelAnimationFrame(frame);
    sized.disconnect();
    visible.disconnect();
    document.removeEventListener("visibilitychange", wake);
    canvas.removeEventListener("pointerdown", down);
    canvas.removeEventListener("pointermove", move);
    for (const end of ["pointerup", "pointercancel"] as const) canvas.removeEventListener(end, up);
    canvas.removeEventListener("webglcontextlost", lost);
    canvas.remove();
    view.scene.traverse(release);
    if (!broken) idle.push(engine);
  };
  if (view.turn) {
    canvas.addEventListener("pointerdown", down);
    canvas.addEventListener("pointermove", move);
    for (const end of ["pointerup", "pointercancel"] as const) canvas.addEventListener(end, up);
  }
  canvas.classList.toggle("turns", !!view.turn);
  canvas.addEventListener("webglcontextlost", lost);
  document.addEventListener("visibilitychange", wake);
  host.prepend(canvas);
  sized.observe(host);
  visible.observe(host);
  fit();
  if (still.matches) view.finish();
  return { change(next) { view.change(next); if (still.matches) view.finish(); wake(); }, close };
}

function release(item: Object3D) {
  if (!(item instanceof Mesh)) return;
  item.geometry.dispose();
  for (const material of [item.material].flat() as Material[]) {
    for (const value of Object.values(material)) if (value?.isTexture) (value as Texture).dispose();
    material.dispose();
  }
}

export const ease = (t: number) => t < .5 ? 4 * t ** 3 : 1 - (2 - 2 * t) ** 3 / 2;
export const between = (low: number, value: number, high: number) => Math.min(high, Math.max(low, value));

/** Paint a texture with ordinary canvas drawing. */
export function sheet(width: number, height: number, draw: (pen: CanvasRenderingContext2D) => void): HTMLCanvasElement {
  const canvas = document.createElement("canvas");
  canvas.width = width;
  canvas.height = height;
  draw(canvas.getContext("2d")!);
  return canvas;
}
