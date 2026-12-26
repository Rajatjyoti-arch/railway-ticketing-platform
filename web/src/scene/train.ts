import { BoxGeometry, BufferGeometry, CanvasTexture, CylinderGeometry, Float32BufferAttribute, Group, Mesh, MeshBasicMaterial, MeshStandardMaterial, SphereGeometry, SRGBColorSpace } from "three";
import { sheet } from "./stage";

/* A modern Indian trainset in metres, built from code. Each car faces +z and stands on the rails at y = 0. */
export const CAR = 23.4, GAP = .7, PITCH = CAR + GAP;
const WIDE = 2048, TALL = 256, NOSE = 6.4;
/** Half of the cross-section, from the skirt up to the middle of the roof. */
const half: [number, number][] = [[1.28, .62], [1.5, .78], [1.6, 1.25], [1.62, 2], [1.6, 2.75], [1.5, 3.3], [1.28, 3.72], [.9, 3.96], [.45, 4.06], [0, 4.08]];
const ring = [...half, ...half.slice(0, -1).reverse().map(([x, y]) => [-x, y] as [number, number])];
const LOW = .62, HIGH = 4.08;

function shell(nose: boolean): BufferGeometry {
  const cuts: number[] = nose ? [] : [-CAR / 2, CAR / 2];
  if (nose) { cuts.push(-CAR / 2); for (let i = 0; i <= 18; i++) cuts.push(CAR / 2 - NOSE + NOSE * (i / 18)); }
  const spots: number[] = [], maps: number[] = [], faces: number[] = [];
  for (const z of cuts) {
    const t = nose ? Math.max(0, (z - CAR / 2 + NOSE) / NOSE) : 0;
    const drop = 1 - .66 * t ** 1.9, squeeze = 1 - .46 * t ** 3.2;
    for (const [x, y] of ring) {
      spots.push(x * squeeze, LOW + (y - LOW) * drop, z);
      maps.push(z / CAR + .5, (y - LOW) / (HIGH - LOW));
    }
  }
  const n = ring.length;
  for (let c = 0; c < cuts.length - 1; c++) for (let i = 0; i < n - 1; i++) {
    const a = c * n + i, b = a + n;
    faces.push(a, a + 1, b, b, a + 1, b + 1);
  }
  const first = 0, final = (cuts.length - 1) * n;
  for (let i = 1; i < n - 1; i++) { faces.push(first, first + i + 1, first + i); faces.push(final, final + i, final + i + 1); }
  const made = new BufferGeometry();
  made.setAttribute("position", new Float32BufferAttribute(spots, 3));
  made.setAttribute("uv", new Float32BufferAttribute(maps, 2));
  made.setIndex(faces);
  made.computeVertexNormals();
  return made;
}

const across = (metres: number) => metres / CAR * WIDE, up = (metres: number) => TALL - (metres - LOW) / (HIGH - LOW) * TALL;
const glassTop = up(2.95), glassLow = up(1.95);
/** Windows and doors for one side. The same shapes are used for the paint and for the light behind them. */
function openings(pen: CanvasRenderingContext2D, nose: boolean, glass: string, door: string, screen: string) {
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
  if (nose) {
    // The windscreen wraps over the slope of the nose.
    pen.fillStyle = screen;
    pen.beginPath();
    pen.moveTo(across(CAR - NOSE + 1.7), 0);
    pen.lineTo(across(CAR - NOSE + 1.1), up(3.35));
    pen.quadraticCurveTo(across(CAR - NOSE + 1.6), up(2.7), across(CAR - NOSE + 4.3), up(3.05));
    pen.lineTo(across(CAR - NOSE + 4.6), 0);
    pen.fill();
  }
}
function paint(nose: boolean) {
  const color = sheet(WIDE, TALL, pen => {
    pen.fillStyle = "#f4f7fb";
    pen.fillRect(0, 0, WIDE, TALL);
    pen.fillStyle = "#c9d3df";
    pen.fillRect(0, 0, WIDE, up(3.75));
    pen.fillStyle = "#1d55a5";
    pen.fillRect(0, up(3.12), WIDE, up(1.78) - up(3.12));
    pen.fillRect(0, up(1.05), WIDE, TALL);
    pen.fillStyle = "#ffcb05";
    pen.fillRect(0, up(1.7), WIDE, 7);
    openings(pen, nose, "#0b1626", "#e6ecf4", "#060d18");
  });
  const light = sheet(WIDE, TALL, pen => {
    pen.fillStyle = "#000";
    pen.fillRect(0, 0, WIDE, TALL);
    openings(pen, nose, "#ffb84d", "#000", "#081322");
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
  const skins = [paint(false), paint(true)] as const, shells = [shell(false), shell(true)] as const;
  const dark = new MeshStandardMaterial({ color: "#1b222c", roughness: .8 }), steel = new MeshStandardMaterial({ color: "#8f9aa8", roughness: .35, metalness: .8 });
  const roof = new MeshStandardMaterial({ color: "#aab6c4", roughness: .6 }), lamp = new MeshBasicMaterial({ color: "#fffbe8", toneMapped: false });
  const [frame, bogie, axle, box, join, bulb] = [new BoxGeometry(2.3, .5, 13), new BoxGeometry(2.5, .42, 3.4), new CylinderGeometry(.46, .46, 2.1, 20),
    new BoxGeometry(1.7, .28, 3.6), new BoxGeometry(2.3, 2.7, GAP + .2), new SphereGeometry(.13, 12, 8)];
  axle.rotateZ(Math.PI / 2);
  return Array.from({ length: count }, (_, i) => {
    const car = new Group(), end = i === 0 || i === count - 1;
    const add = (shape: BufferGeometry, skin: MeshStandardMaterial | MeshBasicMaterial, x: number, y: number, z: number) => {
      const part = new Mesh(shape, skin);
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
    if (i < count - 1) add(join, dark, 0, 2.3, i ? -CAR / 2 - GAP / 2 : -CAR / 2 - GAP / 2);
    if (end) {
      for (const x of [-.62, .62]) add(bulb, lamp, x, 1.32, CAR / 2 - .22);
      if (i) car.userData.flip = true;
    }
    return car;
  });
}
