import { BoxGeometry, DirectionalLight, Group, HemisphereLight, InstancedMesh, Matrix4, Mesh, MeshStandardMaterial, PerspectiveCamera, Quaternion, Scene, Vector3 } from "three";
import { RoundedBoxGeometry } from "three/examples/jsm/geometries/RoundedBoxGeometry.js";
import type { ClassCode } from "../api";
import { between, ease, type View } from "./stage";

/** Berth numbers in one coach, and the short text beside each. */
export interface Places { kind: ClassCode; mine: { number: number; text: string }[] }
interface Bed { x: number; y: number; z: number; w: number; d: number; seat: boolean }

/* Metres. The coach runs along x. The aisle side faces the viewer, and its wall is cut away. */
const WIDE = 3.05;
const layouts: Record<ClassCode, { size: number; group: number; pitch: number; bed(slot: number): Bed }> = {
  SL: open(72, 3), "3A": open(72, 3), "3E": open(80, 3), "2A": open(52, 2),
  "1A": cabin(24), FC: cabin(26), CC: rows(78, 3, 2), EC: rows(56, 2, 2), "2S": rows(108, 3, 3),
};
/** Facing berths across the coach, with a pair along the aisle. */
function open(size: number, tiers: number) {
  const level = tiers === 3 ? [.42, 1.05, 1.68] : [.45, 1.5];
  return { size, group: tiers * 2 + 2, pitch: 2.3, bed(slot: number): Bed {
    if (slot >= tiers * 2) return { x: 1.15, y: slot === tiers * 2 ? .45 : 1.6, z: 1.13, w: 1.9, d: .62, seat: false };
    return { x: slot < tiers ? .36 : 1.94, y: level[slot % tiers]!, z: -.6, w: .62, d: 1.84, seat: false };
  } };
}
/** Closed cabins of four, with the corridor on the near side. */
function cabin(size: number) {
  return { size, group: 4, pitch: 2.5, bed: (slot: number): Bed => ({ x: slot < 2 ? .42 : 2.08, y: slot % 2 ? 1.55 : .45, z: -.5, w: .72, d: 1.95, seat: false }) };
}
function rows(size: number, far: number, near: number) {
  const each = WIDE / (far + near + 1.05);
  return { size, group: far + near, pitch: 1.05, bed: (slot: number): Bed =>
    ({ x: .5, y: .45, z: -WIDE / 2 + each * (slot + .5) + (slot >= far ? each * 1.05 : 0), w: .5, d: each * .88, seat: true }) };
}

export function coach(host: HTMLElement, first: Places): View & { change(next: Places): void } {
  const scene = new Scene(), camera = new PerspectiveCamera(30, 1, .1, 120);
  const sun = new DirectionalLight("#fff4dd", 2.6);
  sun.position.set(5, 10, 8);
  sun.castShadow = true;
  sun.shadow.mapSize.set(1536, 1536);
  Object.assign(sun.shadow.camera, { left: -9, right: 9, top: 7, bottom: -7, far: 40 });
  sun.shadow.bias = -.0005;
  sun.shadow.normalBias = .02;
  scene.add(sun, sun.target, new HemisphereLight("#fff6e8", "#6d6a66", 1.25));
  let room: Group | null = null, labels: View["labels"] = [], middle = 0, spread = 4, ran = 0;
  let spin = .42, tilt = .62, wide = 1, tall = 1;
  const aim = () => {
    const shape = wide / tall, view = Math.tan(camera.fov * Math.PI / 360);
    const away = Math.max(spread / (view * shape), 2.5 / view) * (1 + .5 * (1 - ease(Math.min(1, ran / 1.4))));
    const flat = Math.cos(tilt) * away, turn = spin + .5 * (1 - ease(Math.min(1, ran / 1.4)));
    camera.position.set(middle + Math.sin(turn) * flat, 1 + Math.sin(tilt) * away, Math.cos(turn) * flat);
    camera.lookAt(middle, .95, 0);
  };
  const change = ({ kind, mine }: Places) => {
    if (room) { scene.remove(room); room.traverse(o => { if (o instanceof Mesh) { o.geometry.dispose(); (o.material as MeshStandardMaterial).dispose(); } }); }
    for (const { element } of labels!) element.remove();
    room = new Group();
    const plan = layouts[kind], count = Math.ceil(plan.size / plan.group), long = count * plan.pitch;
    const skin = (color: string, roughness = .7) => new MeshStandardMaterial({ color, roughness });
    const block = (w: number, h: number, d: number, look: MeshStandardMaterial, x: number, y: number, z: number) => {
      const made = new Mesh(new BoxGeometry(w, h, d), look);
      made.position.set(x, y, z);
      made.castShadow = made.receiveShadow = true;
      room!.add(made);
    };
    const wall = skin("#efe9dc"), blue = skin("#1d55a5", .4), cream = skin("#e3dccb"), dark = skin("#223248"), glass = new MeshStandardMaterial({ color: "#9cc4f2", roughness: .1, metalness: .4, emissive: "#5e97d8", emissiveIntensity: .5 });
    const back = -WIDE / 2 - .06, mid = long / 2;
    block(long + .3, .12, WIDE + .24, skin("#7d8792"), mid, -.06, 0);
    block(long + .3, .3, WIDE + .3, dark, mid, -.27, 0);
    // The far wall, with a window for each bay, and the low rest of the near wall.
    block(long + .3, .95, .1, wall, mid, .475, back);
    block(long + .3, .62, .1, wall, mid, 2.02, back);
    block(long + .3, .12, .11, blue, mid, 2.36, back);
    block(long + .3, .2, .1, blue, mid, .1, -back);
    for (const x of [-.1, long + .1]) block(.1, 2.4, WIDE + .2, wall, x, 1.2, 0);
    const gap = plan.pitch < 2 ? 2 : 1, bays = Math.ceil(count / gap), bay = plan.pitch * gap;
    for (let i = 0; i < bays; i++) block(bay - .5, .78, .04, glass, (i + .5) * bay, 1.33, back);
    for (let i = 0; i <= bays; i++) block(.5, .78, .1, wall, Math.min(long, i * bay), 1.33, back);
    if (plan.pitch > 2) for (let i = 0; i <= count; i++) block(.05, 2.2, plan.group === 4 ? 2.05 : 1.9, cream, i * plan.pitch, 1.1, back + (plan.group === 4 ? 1.03 : 1));

    const chosen = new Map(mine.map(m => [m.number, m]));
    const size = (bed: Bed) => new Vector3(bed.w, bed.seat ? .16 : .13, bed.d);
    const pad = new RoundedBoxGeometry(1, 1, 1, 3, .12), rest = new RoundedBoxGeometry(1, 1, 1, 3, .12);
    const usual = skin("#24559b", .7), own = new MeshStandardMaterial({ color: "#ffcb05", emissive: "#ff9d00", emissiveIntensity: .45, roughness: .5 });
    const turned = new Quaternion(), matrix = new Matrix4();
    const lay = (numbers: number[], look: MeshStandardMaterial) => {
      if (!numbers.length) return;
      const pads = new InstancedMesh(pad, look, numbers.length), rests = new InstancedMesh(rest, look, numbers.length);
      numbers.forEach((number, i) => {
        const bed = plan.bed((number - 1) % plan.group), x = bed.x + Math.floor((number - 1) / plan.group) * plan.pitch;
        pads.setMatrixAt(i, matrix.compose(new Vector3(x, bed.y, bed.z), turned, size(bed)));
        // A backrest for a chair, a pillow for a berth.
        rests.setMatrixAt(i, bed.seat ? matrix.compose(new Vector3(x - .22, bed.y + .42, bed.z), turned, new Vector3(.13, .8, bed.d))
          : bed.w > bed.d ? matrix.compose(new Vector3(x - bed.w / 2 + .2, bed.y + .11, bed.z), turned, new Vector3(.28, .12, bed.d * .8))
          : matrix.compose(new Vector3(x, bed.y + .11, bed.z - bed.d / 2 + .2), turned, new Vector3(bed.w * .8, .12, .28)));
      });
      for (const mesh of [pads, rests]) { mesh.castShadow = mesh.receiveShadow = true; mesh.frustumCulled = false; room!.add(mesh); }
    };
    const all = Array.from({ length: plan.size }, (_, i) => i + 1);
    lay(all.filter(n => !chosen.has(n)), usual);
    lay(all.filter(n => chosen.has(n)), own);
    labels = mine.filter(m => m.number <= plan.size).map(m => {
      const bed = plan.bed((m.number - 1) % plan.group), element = document.createElement("span");
      element.className = "sign";
      element.textContent = m.text;
      host.append(element);
      return { element, at: new Vector3(bed.x + Math.floor((m.number - 1) / plan.group) * plan.pitch, bed.y + (bed.seat ? .95 : .3), bed.z + (bed.seat ? 0 : bed.w > bed.d ? 0 : .5)) };
    });
    view.labels = labels;
    const xs = labels.map(l => l.at.x);
    const low = xs.length ? Math.min(...xs) : 1.2, high = xs.length ? Math.max(...xs) : plan.pitch * 2;
    spread = between(2.5, (high - low) / 2 + 1.5, 9);
    middle = (low + high) / 2;
    sun.position.set(middle + 4, 10, 7);
    sun.target.position.set(middle, 0, 0);
    scene.add(room);
    ran = 0;
  };
  const view: View & { change(next: Places): void } = {
    scene, camera, labels, change,
    step(seconds) { ran += seconds; aim(); return ran < 1.4; },
    finish() { ran = 9; aim(); },
    resize(width, height) { wide = width; tall = height; aim(); },
    turn(x, y) { spin = between(-1.1, spin - x * .007, 1.1); tilt = between(.2, tilt + y * .005, 1.4); aim(); },
  };
  change(first);
  return view;
}
