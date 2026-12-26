import { AdditiveBlending, BoxGeometry, BufferGeometry, CanvasTexture, Color, type Curve, CylinderGeometry, Float32BufferAttribute, Fog, Group, HemisphereLight,
  InstancedMesh, DirectionalLight, Matrix4, Mesh, MeshBasicMaterial, MeshStandardMaterial, PerspectiveCamera, PlaneGeometry, QuadraticBezierCurve3, Scene, SRGBColorSpace, Vector3 } from "three";
import type { Station } from "../api";
import { between, ease, sheet, type View } from "./stage";
import { buildTrain, PITCH } from "./train";

export interface Route { stations: Station[]; from: string; to: string }
/* One unit is one degree of latitude. The middle of the country is the origin. */
const EAST = 82.5, NORTH = 22.5, SHRINK = Math.cos(22 * Math.PI / 180), SIDE = 40;
const spot = (s: Station) => new Vector3((s.longitude! - EAST) * SHRINK, 0, NORTH - s.latitude!);
/** Shorter and wider than life, like a model, so it can be seen from this height. */
const CARS = 4, STOUT = 2;

/** A flat strip that follows a curve, like the deck of a viaduct. */
function deck(curve: Curve<Vector3>, width: number, thick: number): BufferGeometry {
  const steps = 160, spots: number[] = [], faces: number[] = [], out = new Vector3();
  for (let i = 0; i <= steps; i++) {
    const p = curve.getPointAt(i / steps), t = curve.getTangentAt(i / steps);
    out.set(t.z, 0, -t.x).normalize().multiplyScalar(width / 2);
    for (const [side, y] of [[1, 0], [-1, 0], [-1, -thick], [1, -thick]] as const) spots.push(p.x + out.x * side, p.y + y, p.z + out.z * side);
  }
  for (let i = 0; i < steps; i++) for (let k = 0; k < 4; k++) {
    const a = i * 4 + k, b = i * 4 + (k + 1) % 4;
    faces.push(a, a + 4, b, b, a + 4, b + 4);
  }
  const made = new BufferGeometry();
  made.setAttribute("position", new Float32BufferAttribute(spots, 3));
  made.setIndex(faces);
  made.computeVertexNormals();
  return made;
}

export function network(host: HTMLElement, first: Route): View & { change(next: Route): void } {
  const scene = new Scene(), camera = new PerspectiveCamera(32, 1, .1, 200);
  scene.fog = new Fog("#0b2347", 30, 75);
  const sun = new DirectionalLight("#dfeaff", 2.4);
  sun.position.set(-8, 14, 12);
  scene.add(sun, new HemisphereLight("#a9c8f5", "#0b2347", 1.6));
  const known = first.stations.filter(s => s.latitude != null);

  // The land is the glow of its own stations, so the picture claims no borders.
  const glow = new CanvasTexture(sheet(1024, 1024, pen => {
    const dot = sheet(64, 64, p => {
      const fade = p.createRadialGradient(32, 32, 0, 32, 32, 32);
      fade.addColorStop(0, "rgba(38,96,176,.05)");
      fade.addColorStop(1, "rgba(78,140,220,0)");
      p.fillStyle = fade;
      p.fillRect(0, 0, 64, 64);
    });
    for (const s of known) { const p = spot(s); pen.drawImage(dot, (p.x / SIDE + .5) * 1024 - 32, (p.z / SIDE + .5) * 1024 - 32); }
  }));
  glow.colorSpace = SRGBColorSpace;
  const land = new Mesh(new PlaneGeometry(SIDE, SIDE), new MeshBasicMaterial({ map: glow, transparent: true, blending: AdditiveBlending, depthWrite: false, fog: false, toneMapped: false }));
  land.rotation.x = -Math.PI / 2;
  scene.add(land);

  // One tower for each station. Its height shows how many trains stop there.
  const tower = new BoxGeometry(1, 1, 1).translate(0, .5, 0);
  const shade = Float32Array.from({ length: tower.attributes.position!.count * 3 }, (_, i) => tower.attributes.position!.getY(Math.floor(i / 3)) > .5 ? 1 : .1);
  tower.setAttribute("color", new Float32BufferAttribute(shade, 3));
  const towers = new InstancedMesh(tower, new MeshBasicMaterial({ vertexColors: true, toneMapped: false }), known.length);
  const most = Math.max(...known.map(s => s.trains), 1), where = new Matrix4(), quiet = new Color("#4d8fe6"), busy = new Color("#ffe9b0"), tint = new Color();
  const shares = known.map(s => Math.sqrt(s.trains / most)), spots = known.map(spot);
  shares.forEach((share, i) => towers.setColorAt(i, tint.copy(quiet).lerp(busy, Math.min(1, share * 1.6))));
  /** Towers shrink for a short journey, and stay low beside the track so they never hide it. */
  const raise = (span: number, track: Vector3[]) => {
    const thick = between(.02, span * .0062, .075), tallest = between(.45, span * .15, 1.7), clear = span * .07;
    spots.forEach((p, i) => {
      const near = Math.min(clear, ...track.map(t => Math.hypot(t.x - p.x, t.z - p.z))) / clear;
      const wide = thick * (.7 + shares[i]!);
      towers.setMatrixAt(i, where.makeScale(wide, thick * .5 + shares[i]! * tallest * (track.length ? near ** 2 : 1), wide).setPosition(p.x, 0, p.z));
    });
    towers.instanceMatrix.needsUpdate = true;
  };
  towers.frustumCulled = false;
  scene.add(towers);

  const cars = buildTrain(CARS), train = new Group();
  train.add(...cars);
  scene.add(train);
  let line: Group | null = null, curve: QuadraticBezierCurve3 | null = null, length = 1, size = 1, ran = 0, eased = 1;
  const labels = [0, 1].map(() => {
    const element = document.createElement("span");
    element.className = "sign";
    host.append(element);
    return { element, at: new Vector3() };
  });
  const goal = { x: 0, z: 0, away: 40 }, start = { ...goal }, now = { ...goal };
  let spin = -.3, tilt = .86, wide = 1, tall = 1;

  const aim = () => {
    const flat = Math.cos(tilt) * now.away;
    camera.position.set(now.x + Math.sin(spin) * flat, Math.sin(tilt) * now.away, now.z + Math.cos(spin) * flat);
    camera.lookAt(now.x, 0, now.z);
  };
  const place = () => {
    if (!curve) return;
    const body = CARS * PITCH * size, run = body + (length - body) * ease(Math.min(1, ran / 8));
    cars.forEach((car, i) => {
      const at = between(0, (run - (i + .5) * PITCH * size) / length, 1), p = curve!.getPointAt(at), t = curve!.getTangentAt(at);
      car.position.copy(p);
      car.scale.set(size * STOUT, size * STOUT, size);
      car.rotation.y = Math.atan2(t.x, t.z) + (car.userData.flip ? Math.PI : 0);
    });
  };
  const frameRoute = () => {
    const ends = labels.map(l => l.at);
    // The search board covers part of the picture, so centre the journey in what is left.
    const cover = host.parentElement?.querySelector(".board-face")?.getBoundingClientRect(), box = host.getBoundingClientRect();
    const beside = cover && cover.right < box.right - 200 && cover.bottom > box.top + 60 && cover.top < box.bottom - 60;
    const left = beside ? cover.right - box.left : 0, free = Math.max(1, wide - left);
    view.left = left;
    camera.setViewOffset(wide, tall, -left / 2, 0, wide, tall);
    if (!curve) { Object.assign(goal, { x: 0, z: 1, away: 62 }); return; }
    const reach = Math.max(1.5, length * .58), slope = Math.tan(camera.fov * Math.PI / 360);
    goal.away = between(6, reach / slope / Math.min(.8, free / tall * .84), 46);
    goal.x = (ends[0]!.x + ends[1]!.x) / 2;
    goal.z = (ends[0]!.z + ends[1]!.z) / 2 - length * .05;
  };

  const change = ({ from, to }: Route) => {
    const [a, b] = [from, to].map(code => known.find(s => s.code === code));
    if (line) { scene.remove(line); line.traverse(o => { if (o instanceof Mesh) { o.geometry.dispose(); (o.material as MeshBasicMaterial).dispose(); } }); line = null; }
    curve = null;
    train.visible = !!a && !!b && a !== b;
    labels.forEach(l => { l.element.hidden = !train.visible; });
    ran = eased = 0;
    Object.assign(start, now);
    if (!a || !b || a === b) { land.material.opacity = 1; raise(9, []); frameRoute(); return; }
    const [p, q] = [spot(a), spot(b)], span = p.distanceTo(q);
    size = between(.0022, span / (CARS * PITCH) * .46, .05);
    const high = 9 * size;
    p.y = q.y = high;
    const middle = p.clone().add(q).multiplyScalar(.5), bend = new Vector3(q.z - p.z, 0, p.x - q.x).multiplyScalar(.16);
    curve = new QuadraticBezierCurve3(p, middle.add(bend), q);
    length = curve.getLength();
    raise(span, curve.getSpacedPoints(40));
    land.material.opacity = between(.42, span / 11, 1);
    line = new Group();
    const yellow = new MeshStandardMaterial({ color: "#ffcb05", emissive: "#ffb000", emissiveIntensity: .35, roughness: .5 });
    line.add(new Mesh(deck(curve, 4.4 * STOUT * size, 1.6 * size), yellow));
    const count = Math.max(6, Math.round(length / (15 * size))), piers = new InstancedMesh(new CylinderGeometry(.9 * size, 1.2 * size, high, 8), new MeshStandardMaterial({ color: "#c99a00", roughness: .8 }), count + 1);
    for (let i = 0; i <= count; i++) { const at = curve.getPointAt(i / count); piers.setMatrixAt(i, where.makeTranslation(at.x, high / 2 - size, at.z)); }
    line.add(piers);
    for (const end of [p, q]) {
      const pad = new Mesh(new CylinderGeometry(8 * size, 8 * size, high, 40), yellow);
      pad.position.set(end.x, high / 2 - .55 * size, end.z);
      line.add(pad);
    }
    scene.add(line);
    [a, b].forEach((s, i) => { labels[i]!.element.textContent = s.name; labels[i]!.at.copy(i ? q : p).add(q.clone().sub(p).setLength((i ? 9 : -9) * size)).setY(high + 9 * size); });
    frameRoute();
    place();
  };
  const view: View & { change(next: Route): void } = {
    scene, camera, labels, change,
    step(seconds) {
      ran += seconds;
      eased = Math.min(1, eased + seconds / 1.6);
      for (const key of ["x", "z", "away"] as const) now[key] = start[key] + (goal[key] - start[key]) * ease(eased);
      place();
      aim();
      return eased < 1 || (curve !== null && ran < 8);
    },
    finish() { ran = 99; eased = 1; Object.assign(now, goal); place(); aim(); },
    resize(width, height) { wide = width; tall = height; frameRoute(); if (eased >= 1) Object.assign(now, goal); aim(); },
    turn(x, y) { spin -= x * .006; tilt = between(.32, tilt + y * .005, 1.35); aim(); },
  };
  Object.assign(now, { x: 0, z: 0, away: 58 });
  change(first);
  return view;
}
