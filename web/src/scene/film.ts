import { AdditiveBlending, BoxGeometry, CanvasTexture, Color, DirectionalLight, Group, HemisphereLight, InstancedMesh, Matrix4, Mesh, MeshBasicMaterial, MeshStandardMaterial,
  PerspectiveCamera, PlaneGeometry, PointLight, Quaternion, RepeatWrapping, Scene, Sprite, SpriteMaterial, SRGBColorSpace, Vector3 } from "three";
import { RoundedBoxGeometry } from "three/examples/jsm/geometries/RoundedBoxGeometry.js";
import { between, sheet, type View } from "./stage";
import { buildTrain, CAR, PITCH } from "./train";

/* The opening film. Scrolling moves the camera from the platform to the nose, through the
   windscreen, and down the coach. The tip of the nose is at 0, and the train runs back along -z. */
const ENTER = .5, FLOOR = 1.18, LONG = 24, ROOF = 2.42, SIDE = 1.5;
type Shot = { at: number; from: [number, number, number]; to: [number, number, number]; wide: number };
const shots: Shot[] = [
  { at: 0, from: [7, 1.3, 10.4], to: [-1.2, 3.85, -4.2], wide: 36 },
  { at: .2, from: [3.6, 1.7, 7.8], to: [-.3, 2.2, -3.5], wide: 33 },
  { at: .36, from: [.5, 2.35, 5.4], to: [0, 2.3, -4], wide: 34 },
  { at: ENTER, from: [0, 2.75, -1.35], to: [0, 2.6, -8], wide: 40 },
  { at: ENTER + .0001, from: [0, FLOOR + 1.5, -6.6], to: [0, FLOOR + 1.2, -16], wide: 62 },
  { at: 1, from: [0, FLOOR + 1.42, -12.4], to: [0, FLOOR + 1.12, -24], wide: 56 },
];

export function film(_host: HTMLElement, first: number): View & { change(next: number): void } {
  const scene = new Scene(), camera = new PerspectiveCamera(34, 1, .05, 200);
  scene.background = new Color("#000");
  const outside = new Group(), inside = coach(), lamps: { light: DirectionalLight | PointLight | HemisphereLight | SpriteMaterial; full: number }[] = [];

  const train = new Group();
  buildTrain(4).forEach((car, i) => { car.position.z = -CAR / 2 - i * PITCH; car.rotation.y = car.userData.flip ? Math.PI : 0; train.add(car); });
  // A second train upside down under a dark, half clear floor reads as a polished reflection.
  const mirror = train.clone();
  mirror.scale.y = -1;
  mirror.position.y = -.02;
  const ground = new Mesh(new PlaneGeometry(400, 400), new MeshBasicMaterial({ color: "#000", transparent: true, opacity: .84 }));
  ground.rotation.x = -Math.PI / 2;
  const light = (color: string, full: number, x: number, y: number, z: number) => {
    const made = new DirectionalLight(color, full);
    made.position.set(x, y, z);
    lamps.push({ light: made, full });
    outside.add(made);
  };
  light("#ffffff", 1.5, 9, 7, 5);
  light("#9cc4ff", 2.4, -10, 5, -8);
  light("#ffffff", .8, 0, 12, -4);
  const glow = new CanvasTexture(sheet(128, 128, pen => {
    const fade = pen.createRadialGradient(64, 64, 0, 64, 64, 64);
    for (const [stop, tone] of [[0, "rgb(255 250 235)"], [.12, "rgb(255 244 214 / .55)"], [.4, "rgb(190 214 255 / .12)"], [1, "rgb(120 160 255 / 0)"]] as const) fade.addColorStop(stop, tone);
    pen.fillStyle = fade;
    pen.fillRect(0, 0, 128, 128);
  }));
  for (const x of [-.98, .98]) {
    const flare = new Sprite(new SpriteMaterial({ map: glow, blending: AdditiveBlending, depthWrite: false, transparent: true }));
    flare.position.set(x, 1.72, -.78);
    flare.scale.setScalar(1.3);
    lamps.push({ light: flare.material, full: .8 });
    outside.add(flare);
  }
  outside.add(train, mirror, ground);
  // Darkness for the moment the camera passes through the glass.
  const veil = new Mesh(new PlaneGeometry(4, 4), new MeshBasicMaterial({ color: "#000", transparent: true, depthTest: false }));
  veil.position.z = -.2;
  veil.renderOrder = 9;
  camera.add(veil);
  scene.add(outside, inside, camera);

  const from = new Vector3(), to = new Vector3(), next = new Vector3();
  let goal = first, now = first, lit = 0, shape = 1;
  const place = () => {
    const i = Math.max(1, shots.findIndex(s => s.at >= now)), a = shots[i - 1]!, b = shots[i]!;
    const t = between(0, (now - a.at) / (b.at - a.at), 1);
    // A smooth curve through the shots outside, and a steady glide inside.
    const [w, x, y, z] = [i > 1 && i < 4 ? shots[i - 2]! : a, a, b, i < 3 ? shots[i + 1]! : b];
    const blend = (key: "from" | "to", out: Vector3) => [0, 1, 2].forEach(k => {
      const [p, q, r, s] = [w[key][k]!, x[key][k]!, y[key][k]!, z[key][k]!];
      out.setComponent(k, i > 4 ? q + (r - q) * t : q + .5 * t * (r - p + t * (2 * p - 5 * q + 4 * r - s + t * (3 * (q - r) + s - p))));
    });
    blend("from", from);
    blend("to", to);
    // A tall screen needs more room beside the train.
    if (now < ENTER) from.add(next.subVectors(from, to).multiplyScalar((shape < 1 ? .5 : 0) * (1 - now / ENTER)));
    if (shape < 1) to.y += 1.3 * between(0, 1 - now / .2, 1);
    camera.position.copy(from);
    camera.lookAt(to);
    camera.fov = (a.wide + (b.wide - a.wide) * t) * (shape < 1 ? 1.22 : 1);
    camera.updateProjectionMatrix();
    const isIn = now > ENTER;
    outside.visible = !isIn;
    inside.visible = isIn;
    veil.material.opacity = isIn ? 1 - between(0, (now - ENTER) / .09, 1) : between(0, (now - ENTER + .05) / .045, 1);
    veil.visible = veil.material.opacity > 0;
    for (const { light: lamp, full } of lamps) if (lamp instanceof SpriteMaterial) lamp.opacity = full * lit * (1 - between(0, (now - .3) / .15, 1)); else lamp.intensity = full * lit;
    scene.environmentIntensity = isIn ? .5 : .38 * lit;
  };
  return {
    scene, camera,
    change(at) { goal = at; },
    step(seconds) {
      lit = Math.min(1, lit + seconds / 1.3);
      now = Math.abs(goal - now) < .0004 ? goal : now + (goal - now) * (1 - Math.exp(-seconds * 7));
      place();
      return lit < 1 || now !== goal;
    },
    finish() { lit = 1; now = goal; place(); },
    resize(width, height) { shape = width / height; place(); },
  };
}

/** A chair car as seen from the aisle: three seats, two seats, racks above and daylight outside. */
function coach() {
  const room = new Group(), back = -6 - LONG;
  room.position.y = FLOOR;
  const skin = (color: string, roughness = .6, metalness = 0) => new MeshStandardMaterial({ color, roughness, metalness });
  const block = (w: number, h: number, d: number, look: MeshStandardMaterial | MeshBasicMaterial, x: number, y: number, z = -6 - LONG / 2) => {
    const made = new Mesh(new BoxGeometry(w, h, d), look);
    made.position.set(x, y, z);
    room.add(made);
    return made;
  };
  const wall = skin("#f1efeb"), trim = skin("#c9ccd1", .35, .5), glare = new MeshBasicMaterial({ color: "#fffaf0", toneMapped: false });
  const carpet = new CanvasTexture(sheet(128, 128, pen => {
    pen.fillStyle = "#59626f";
    pen.fillRect(0, 0, 128, 128);
    for (let i = 0; i < 900; i++) { pen.fillStyle = i % 2 ? "#626c7a" : "#525a66"; pen.fillRect(i * 37 % 128, i * 91 % 127, 2, 2); }
  }));
  carpet.wrapS = carpet.wrapT = RepeatWrapping;
  carpet.repeat.set(3, 24);
  carpet.colorSpace = SRGBColorSpace;
  block(SIDE * 2, .06, LONG, new MeshStandardMaterial({ map: carpet, roughness: .95 }), 0, -.03);
  // The country outside: sky, a far line of trees and fields.
  const view = new CanvasTexture(sheet(1024, 256, pen => {
    const sky = pen.createLinearGradient(0, 0, 0, 256);
    for (const [stop, tone] of [[0, "#8fc1f5"], [.45, "#dcecfb"], [.56, "#fdf3dc"], [.57, "#8aa66a"], [.75, "#a8bb73"], [1, "#c5c487"]] as const) sky.addColorStop(stop, tone);
    pen.fillStyle = sky;
    pen.fillRect(0, 0, 1024, 256);
    for (let i = 0; i < 90; i++) { const x = i * 311 % 1024, size = 5 + i * 7 % 16; pen.fillStyle = i % 3 ? "#5f8257" : "#4b6e4b"; pen.beginPath(); pen.ellipse(x, 146 - size * .2, size * 1.6, size, 0, 0, 7); pen.fill(); }
  }));
  view.colorSpace = SRGBColorSpace;
  view.wrapS = RepeatWrapping;
  view.repeat.x = 2;
  for (const side of [-1, 1]) {
    const x = side * SIDE;
    block(.08, .82, LONG, wall, x, .41);
    block(.08, .62, LONG, wall, x, 1.93);
    const scenery = new Mesh(new PlaneGeometry(LONG, .84), new MeshBasicMaterial({ map: view, toneMapped: false }));
    scenery.position.set(side * (SIDE + .03), 1.22, -6 - LONG / 2);
    scenery.rotation.y = -side * Math.PI / 2;
    room.add(scenery);
    for (let i = 0; i <= 12; i++) block(.09, .84, .16, wall, x, 1.22, -6 - i * 2);
    block(.05, .035, LONG, trim, x - side * .05, .83);
    // The rack, its bright edge and the light under it.
    block(.5, .035, LONG, skin("#e9ebee", .3, .3), x - side * .27, 1.72);
    block(.03, .07, LONG, trim, x - side * .52, 1.74);
    block(.025, .02, LONG, glare, x - side * .5, 1.695);
    // The ceiling slopes up from the rack to a flat middle.
    block(.72, .05, LONG, wall, x - side * .42, ROOF - .14).rotation.z = side * -.36;
    block(.1, .02, LONG, glare, side * .42, ROOF - .045);
  }
  block(1.5, .05, LONG, skin("#fbfaf8"), 0, ROOF);
  // The far end: a glass door, and the sign above it.
  block(SIDE * 2, ROOF, .08, wall, 0, ROOF / 2, back);
  block(.96, 1.98, .05, skin("#aebdcd", .12, .3), 0, .99, back + .06);
  for (const x of [-.5, .5]) block(.05, 2, .08, trim, x, 1, back + .08);
  const sign = new CanvasTexture(sheet(512, 96, pen => {
    pen.fillStyle = "#0a0d12";
    pen.fillRect(0, 0, 512, 96);
    pen.fillStyle = "#ffb347";
    pen.font = "600 50px system-ui, sans-serif";
    pen.textAlign = "center";
    pen.fillText("Welcome aboard", 256, 66);
  }));
  sign.colorSpace = SRGBColorSpace;
  block(1, .19, .05, new MeshBasicMaterial({ map: sign, toneMapped: false }), 0, 2.14, back + .08);

  const cloth = skin("#1f4f9e", .85), shellWhite = skin("#e4e7eb", .4), dark = skin("#2a3038", .5), linen = skin("#f4f6f9", .9);
  const seats: [number, number][] = [];
  for (let row = 0; row < 22; row++) for (const x of [-1.24, -.8, -.36 - .02, .78, 1.23]) seats.push([x, -7.2 - row * 1.02]);
  const round = (w: number, h: number, d: number, r: number) => new RoundedBoxGeometry(w, h, d, 3, r), lean = new Quaternion().setFromAxisAngle(new Vector3(1, 0, 0), -.16), flat = new Quaternion();
  const put = (shape: RoundedBoxGeometry, look: MeshStandardMaterial, y: number, z: number, turn = flat, aside = 0) => {
    const many = new InstancedMesh(shape, look, seats.length), where = new Matrix4(), one = new Vector3(1, 1, 1);
    seats.forEach(([x, deep], i) => many.setMatrixAt(i, where.compose(new Vector3(x + aside, y, deep + z), turn, one)));
    many.frustumCulled = false;
    room.add(many);
  };
  put(round(.42, .13, .46, .055), cloth, .43, .02);
  put(round(.42, .72, .11, .05), cloth, .82, -.25, lean);
  put(round(.43, .76, .05, .024), shellWhite, .82, -.31, lean);
  put(round(.3, .17, .1, .045), linen, 1.12, -.262, lean);
  put(round(.05, .05, .4, .02), dark, .64, -.02, flat, -.218);
  put(round(.05, .05, .4, .02), dark, .64, -.02, flat, .218);
  put(round(.3, .34, .1, .03), dark, .2, -.05);

  room.add(new HemisphereLight("#ffffff", "#8d8578", 1.5));
  for (const z of [-9, -16, -24]) { const lamp = new PointLight("#fff3df", 5, 10, 1.6); lamp.position.set(0, 2, z); room.add(lamp); }
  for (const side of [-1, 1]) { const day = new DirectionalLight("#fff6e4", side > 0 ? .9 : .35); day.position.set(side * 6, 3, 2); room.add(day); }
  return room;
}
