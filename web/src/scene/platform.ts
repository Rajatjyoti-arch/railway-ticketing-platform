import { BoxGeometry, CanvasTexture, CylinderGeometry, DirectionalLight, Fog, Group, HemisphereLight, InstancedMesh, Matrix4, Mesh, MeshBasicMaterial,
  MeshStandardMaterial, PerspectiveCamera, PlaneGeometry, PointLight, RepeatWrapping, Scene, SRGBColorSpace } from "three";
import { sheet, type View } from "./stage";
import { buildTrain, CAR, PITCH } from "./train";

/** A train pulls in at a platform once, then waits. The track runs along x. */
export function platform(host: HTMLElement): View & { change(next: string): void } {
  const scene = new Scene(), camera = new PerspectiveCamera(30, 1, .1, 400);
  scene.fog = new Fog("#1b4478", 40, 150);
  const moon = new DirectionalLight("#dbe8ff", 2);
  moon.position.set(18, 26, 24);
  moon.castShadow = true;
  moon.shadow.mapSize.set(2048, 1024);
  Object.assign(moon.shadow.camera, { left: -50, right: 40, top: 16, bottom: -16, far: 90 });
  moon.shadow.bias = -.0006;
  scene.add(moon, new HemisphereLight("#9dc0f2", "#14243c", 1));
  const block = (w: number, h: number, d: number, skin: MeshStandardMaterial | MeshBasicMaterial, x: number, y: number, z: number) => {
    const made = new Mesh(new BoxGeometry(w, h, d), skin);
    made.position.set(x, y, z);
    made.receiveShadow = true;
    scene.add(made);
    return made;
  };
  const tiles = new CanvasTexture(sheet(256, 256, pen => {
    pen.fillStyle = "#5c6e88";
    pen.fillRect(0, 0, 256, 256);
    pen.strokeStyle = "#4d5f79";
    pen.lineWidth = 3;
    for (const i of [0, 128, 256]) { pen.strokeRect(i, -4, 128, 300); pen.strokeRect(-4, i, 300, 128); }
  }));
  tiles.wrapS = tiles.wrapT = RepeatWrapping;
  tiles.repeat.set(110, 17);
  tiles.colorSpace = SRGBColorSpace;
  const plain = (color: string, roughness = .9) => new MeshStandardMaterial({ color, roughness });
  const far = 260, floor = 1.05;
  const top = new Mesh(new PlaneGeometry(far, 40), new MeshStandardMaterial({ map: tiles, roughness: .42 }));
  top.rotation.x = -Math.PI / 2;
  top.position.set(0, floor, 22.1);
  top.receiveShadow = true;
  scene.add(top);
  block(far, floor, .3, plain("#dfe6ee"), 0, floor / 2, 2.05);
  block(far, .03, .7, plain("#ffcb05", .6), 0, floor + .012, 3.1);
  block(far * 3, .4, 400, plain("#1a2a42"), 0, -.45, -190);
  block(far, .25, 5, plain("#39475b"), 0, -.18, 0);
  for (const z of [-.84, .84]) block(far, .17, .08, new MeshStandardMaterial({ color: "#c2ccd8", roughness: .25, metalness: .9 }), 0, .02, z);
  const sleepers = new InstancedMesh(new BoxGeometry(.26, .16, 2.7), plain("#77808d"), 330), where = new Matrix4();
  for (let i = 0; i < 330; i++) sleepers.setMatrixAt(i, where.makeTranslation(-165 + i, -.1, 0));
  scene.add(sleepers);

  // The roof stands behind the train, on the island between the tracks.
  const steel = plain("#31557f", .5), lit = new MeshBasicMaterial({ color: "#ffeec4", toneMapped: false });
  block(far, 1, 7, plain("#5d6f87"), 0, .5, -6.2);
  block(far, .25, 9, plain("#234468", .7), 0, 6.4, -6.2);
  block(far, .12, .22, plain("#ffcb05", .6), 0, 6.18, -1.7);
  const posts = new InstancedMesh(new CylinderGeometry(.16, .2, 5.4, 12), steel, 24), strips = new InstancedMesh(new BoxGeometry(4.6, .08, .3), lit, 24);
  for (let i = 0; i < 24; i++) {
    posts.setMatrixAt(i, where.makeTranslation(-130 + i * 11, 3.7, -6.2));
    strips.setMatrixAt(i, where.makeTranslation(-124.5 + i * 11, 6.24, -4.4));
  }
  scene.add(posts, strips);
  for (const x of [-26, -4, 18]) { const glow = new PointLight("#ffe2a6", 60, 26); glow.position.set(x, 5.4, -3.4); scene.add(glow); }

  const cars = buildTrain(8), train = new Group();
  cars.forEach((car, i) => { car.position.x = -i * PITCH - CAR / 2; car.rotation.y = Math.PI / 2 + (car.userData.flip ? Math.PI : 0); train.add(car); });
  train.position.z = 0;
  scene.add(train);
  const lamp = new PointLight("#fff6d8", 40, 22);
  lamp.position.set(3, 1.6, .4);
  train.add(lamp);
  const LONG = 4.2;
  let ran = 0;
  const place = () => { const left = 1 - Math.min(1, ran / LONG); train.position.x = -110 * left ** 2.6; };
  return {
    scene, camera,
    change() { ran = 0; },
    step(seconds) { ran += seconds; place(); return ran < LONG; },
    finish() { ran = LONG; place(); },
    resize(width, height) {
      const cover = host.parentElement?.querySelector(".board-face")?.getBoundingClientRect(), box = host.getBoundingClientRect();
      const left = cover && cover.right < box.right - 200 ? cover.right - box.left : 0, hero = height > 330;
      camera.fov = hero ? 34 : between(width / height);
      camera.position.set(hero ? 11 : 12, hero ? 3.6 : 3.1, hero ? 15 : 13);
      camera.lookAt(hero ? -4 : -9, hero ? 2.4 : 2.7, 0);
      if (left) camera.setViewOffset(width, height, -left / 2, 0, width, height); else camera.clearViewOffset();
    },
  };
}
/** A wide, low strip needs a narrow angle, or the train looks tiny. */
const between = (shape: number) => Math.min(30, Math.max(16, 88 / shape));
