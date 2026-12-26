import { BoxGeometry, BufferGeometry, CanvasTexture, CatmullRomCurve3, CylinderGeometry, Float32BufferAttribute, Group, Mesh, MeshPhysicalMaterial, MeshStandardMaterial, SRGBColorSpace, Vector3 } from "three";
import { between, sheet } from "./stage";

/* A modern Indian trainset in metres, built from code. Each car faces +z and stands on the rails at y = 0. */
export const CAR = 23.4, GAP = .7, PITCH = CAR + GAP;
export const NOSE = 6;
const WIDE = 2048, TALL = 256;
/** Half of the cross-section, from the skirt up to the middle of the roof. */
const half: [number, number][] = [[1.28, .62], [1.5, .78], [1.6, 1.25], [1.62, 2], [1.6, 2.75], [1.5, 3.3], [1.28, 3.72], [.9, 3.96], [.45, 4.06], [0, 4.08]];
const ring = new CatmullRomCurve3([...half, ...half.slice(0, -1).reverse().map(([x, y]) => [-x, y] as const)].map(([x, y]) => new Vector3(x, y, 0))).getPoints(54);
const LOW = .62, HIGH = 4.08;

/** Sections of the body joined into one skin. `at` places a section, and `map` says where its paint is. */
function skin(sections: number, at: (i: number, p: Vector3) => [number, number, number], map: (i: number, j: number, p: Vector3) => [number, number]) {
  const spots: number[] = [], maps: number[] = [], faces: number[] = [], n = ring.length;
  for (let i = 0; i < sections; i++) ring.forEach((p, j) => { spots.push(...at(i, p)); maps.push(...map(i, j, p)); });
  for (let c = 0; c < sections - 1; c++) for (let i = 0; i < n - 1; i++) {
    const a = c * n + i, b = a + n;
    faces.push(a, a + 1, b, b, a + 1, b + 1);
  }
  const made = new BufferGeometry();
  made.setAttribute("position", new Float32BufferAttribute(spots, 3));
  made.setAttribute("uv", new Float32BufferAttribute(maps, 2));
  made.setIndex(faces);
  made.computeVertexNormals();
  return made;
}
function shell(nose: boolean) {
  const ends = [-CAR / 2, nose ? CAR / 2 - NOSE : CAR / 2];
  return skin(2, (i, p) => [p.x, p.y, ends[i]!], (i, _, p) => [ends[i]! / CAR + .5, (p.y - LOW) / (HIGH - LOW)]);
}

/** The nose narrows and drops from the body (0) to its rounded tip (1). */
const width = (t: number) => Math.sqrt(1 - t ** 3), top = (t: number) => 1 + 3.08 * (1 - t ** 1.7) ** .8, foot = (t: number) => 1 - .38 * Math.sqrt(1 - t ** 5);
const CUTS = 48, along = (i: number) => 1 - (1 - i / (CUTS - 1)) ** 1.9;
const cone = () => skin(CUTS, (i, p) => {
  const t = along(i), low = foot(t);
  return [p.x * width(t), low + (p.y - LOW) / (HIGH - LOW) * (top(t) - low), CAR / 2 - NOSE + NOSE * t];
}, (i, j) => [j / (ring.length - 1), along(i)]);

/** The nose is painted dot by dot, because its shapes bend over every side at once. */
function livery() {
  const SIZE = 640, [color, light, gloss] = [0, 1, 2].map(() => new Uint8ClampedArray(SIZE * SIZE * 4)) as [Uint8ClampedArray, Uint8ClampedArray, Uint8ClampedArray];
  const edge = (value: number, soft: number) => between(0, value / soft + .5, 1);
  for (let row = 0; row < SIZE; row++) for (let column = 0; column < SIZE; column++) {
    const t = 1 - (row + .5) / SIZE, s = (column + .5) / SIZE * (ring.length - 1), j = Math.floor(s);
    const a = ring[j]!, b = ring[Math.min(ring.length - 1, j + 1)]!, high = (a.y + (b.y - a.y) * (s - j) - LOW) / (HIGH - LOW);
    // 0 on the roof line, 1 at the skirt.
    const down = Math.abs(2 * (column + .5) / SIZE - 1);
    const paint = [238, 98, 30];
    const over = (tint: number[], amount: number) => { for (let k = 0; k < 3; k++) paint[k] = paint[k]! + (tint[k]! - paint[k]!) * amount; };
    // The dark window band sweeps down and thins out towards the tip.
    const sweep = t ** 1.6 * .16;
    over([50, 50, 53], Math.min(edge(high - (.335 + sweep), .008), edge(.72 - t ** 1.2 * .12 - high, .008), edge(.8 - t, .01)));
    over([140, 144, 148], edge(.124 - high, .008));
    // One black mask holds the windscreen and runs down to the lamps.
    const mask = .56 * Math.sqrt(Math.max(0, 1 - ((t - .56) / .36) ** 2)) ** .8;
    // A pale band frames the mask.
    over([186, 190, 194], edge(mask + .07 - down, .02) * edge(t - .2, .02));
    const black = edge(mask - down - .012, .02);
    over([7, 9, 13], black);
    const pane = .42 * Math.sqrt(Math.max(0, 1 - ((t - .49) / .235) ** 2)) ** .55, glass = edge(pane - down, .012);
    over([13, 24, 40], glass);
    // Two slim lamps on each side, inside a dark socket.
    const bend = down - (.6 - (t - .8) * .9), socket = Math.min(edge(.052 - Math.abs(bend), .012), edge(.075 - Math.abs(t - .845), .012));
    over([8, 10, 14], socket);
    const lamp = Math.min(edge(.026 - Math.abs(bend), .01), edge(.055 - Math.abs(t - .845), .01));
    over([255, 255, 255], lamp);
    const at = (row * SIZE + column) * 4, rough = 66 - 48 * glass - 30 * black * (1 - glass);
    color.set([...paint, 255], at);
    light.set([lamp * 255, lamp * 247, lamp * 226, 255], at);
    gloss.set([0, rough, 0, 255], at);
  }
  const [map, emissiveMap, roughnessMap] = [color, light, gloss].map((dots, i) => {
    const texture = new CanvasTexture(sheet(SIZE, SIZE, pen => pen.putImageData(new ImageData(dots as Uint8ClampedArray<ArrayBuffer>, SIZE, SIZE), 0, 0)));
    if (i < 2) texture.colorSpace = SRGBColorSpace;
    texture.anisotropy = 8;
    return texture;
  });
  return new MeshPhysicalMaterial({ map: map!, emissiveMap: emissiveMap!, emissive: "#ffffff", emissiveIntensity: 2.2, roughnessMap: roughnessMap!, roughness: 1, metalness: .05, clearcoat: .6, clearcoatRoughness: .12 });
}

const across = (metres: number) => metres / CAR * WIDE, up = (metres: number) => TALL - (metres - LOW) / (HIGH - LOW) * TALL;
const glassTop = up(2.95), glassLow = up(1.95);
/** Windows and doors for one side. The same shapes are used for the paint and for the light behind them. */
function openings(pen: CanvasRenderingContext2D, nose: boolean, glass: string, door: string) {
  const start = across(1), end = across(nose ? CAR - NOSE - 1.2 : CAR - 1);
  for (const x of nose ? [start] : [start, end - across(1.1)]) {
    pen.fillStyle = door;
    pen.fillRect(x, up(3.1), across(1.1), up(.95) - up(3.1));
    pen.fillStyle = glass;
    pen.beginPath();
    pen.roundRect(x + across(.25), up(2.9), across(.6), up(1.9) - up(2.9), 8);
    pen.fill();
  }
  const from = start + across(2), to = nose ? end : end - across(2), count = Math.round((to - from) / across(1.72));
  pen.fillStyle = glass;
  for (let i = 0; i < count; i++) {
    pen.beginPath();
    pen.roundRect(from + (to - from) * i / count + 6, glassTop, (to - from) / count - 14, glassLow - glassTop, 12);
    pen.fill();
  }
}
function paint(nose: boolean) {
  const color = sheet(WIDE * 2, TALL * 2, pen => {
    pen.scale(2, 2);
    pen.fillStyle = "#8e9295";
    pen.fillRect(0, 0, WIDE, TALL);
    pen.fillStyle = "#ea6a30";
    pen.fillRect(0, 0, WIDE, up(3.75));
    pen.fillStyle = "#343436";
    pen.fillRect(0, up(3.4), WIDE, up(1.72) - up(3.4));
    pen.fillStyle = "#ee621e";
    pen.fillRect(0, up(1.72), WIDE, up(1.32) - up(1.72));
    openings(pen, nose, "#0c0e12", "#ee621e");
  });
  const light = sheet(WIDE * 2, TALL * 2, pen => {
    pen.scale(2, 2);
    pen.fillStyle = "#000";
    pen.fillRect(0, 0, WIDE, TALL);
    openings(pen, nose, "#ffd9a0", "#000");
  });
  const [map, emissiveMap] = [color, light].map(canvas => {
    const texture = new CanvasTexture(canvas);
    texture.colorSpace = SRGBColorSpace;
    texture.anisotropy = 8;
    return texture;
  });
  return new MeshStandardMaterial({ map: map!, emissiveMap: emissiveMap!, emissive: "#ffffff", emissiveIntensity: .95, roughness: .28, metalness: .15 });
}

/** The first car is the front of the train. */
export function buildTrain(count: number): Group[] {
  const tip = cone(), face = livery();
  const skins = [paint(false), paint(true)] as const, shells = [shell(false), shell(true)] as const;
  const dark = new MeshStandardMaterial({ color: "#1b222c", roughness: .8 }), steel = new MeshStandardMaterial({ color: "#8f9aa8", roughness: .35, metalness: .8 });
  const roof = new MeshStandardMaterial({ color: "#aab6c4", roughness: .6 });
  const [frame, bogie, axle, box, join] = [new BoxGeometry(2.3, .5, 13), new BoxGeometry(2.5, .42, 3.4), new CylinderGeometry(.46, .46, 2.1, 20),
    new BoxGeometry(1.7, .28, 3.6), new BoxGeometry(2.3, 2.7, GAP + .2)];
  axle.rotateZ(Math.PI / 2);
  return Array.from({ length: count }, (_, i) => {
    const car = new Group(), end = i === 0 || i === count - 1;
    const add = (shape: BufferGeometry, look: MeshStandardMaterial, x: number, y: number, z: number) => {
      const part = new Mesh(shape, look);
      part.position.set(x, y, z);
      part.castShadow = true;
      car.add(part);
      return part;
    };
    add(shells[end ? 1 : 0], skins[end ? 1 : 0], 0, 0, 0).receiveShadow = true;
    add(frame, dark, 0, .72, 0);
    for (const z of [-7.8, 7.4]) {
      add(bogie, dark, 0, .62, z);
      for (const w of [-1.15, 1.15]) add(axle, steel, 0, .46, z + w);
    }
    for (const z of end ? [-6, 1] : [-6, 6]) add(box, roof, 0, 4.12, z);
    if (i < count - 1) add(join, dark, 0, 2.3, -CAR / 2 - GAP / 2);
    if (end) {
      add(tip, face, 0, 0, 0).receiveShadow = true;
      if (i) car.userData.flip = true;
    }
    return car;
  });
}
