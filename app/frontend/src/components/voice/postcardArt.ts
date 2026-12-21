import { avatarSrc } from '../../stores/avatarCache';
import { avatarColor, initialOf } from '../../ui/avatarColor';

type Guest = { id: string; name: string; avatar?: string | null };
type Scene = { title: string; room: string; date: string; guests: Guest[] };
const cream = '#fff4da';
const gold = '#ffcc77';
const colors = ['#495788', '#775480', '#276b64', '#944d52', '#895531', '#406187', '#516435', '#396d7d'];

async function portrait(address?: string | null) {
  if (!address) return;
  const src = await avatarSrc(address);
  if (!/^(blob:|data:image\/)/i.test(src)) return;
  const image = new Image();
  image.src = src;
  await image.decode();
  return image;
}

function fitLabel(c: CanvasRenderingContext2D, text: string, width: number) {
  if (c.measureText(text).width <= width) return text;
  const chars = Array.from(text);
  let length = 0;
  while (length < chars.length && c.measureText(chars.slice(0, length + 1).join('') + '…').width <= width) length++;
  return chars.slice(0, length).join('').trimEnd() + '…';
}

function night(c: CanvasRenderingContext2D) {
  const sky = c.createLinearGradient(0, 0, 0, 900);
  sky.addColorStop(0, '#102238');
  sky.addColorStop(.58, '#194056');
  sky.addColorStop(1, '#458a87');
  c.fillStyle = sky;
  c.fillRect(0, 0, 1400, 900);
  // Fixed stars keep the composition stable across exports.
  for (let i = 1; i < 245; i++) {
    const x = (i * 193) % 1400;
    const y = (i * i * 31 + 79 * i) % 850;
    const r = i % 9 === 0 ? 9 : 1 + (i % 3);
    if (x > 198 && x < 1202 && y < 193) continue;
    c.fillStyle = r === 9 ? gold : '#ffffff66';
    c.beginPath();
    if (r === 9) {
      for (let p = 0; p < 8; p++) {
        const d = p % 2 ? r * .26 : r;
        c.lineTo(x + Math.cos(p * Math.PI / 4) * d, y + Math.sin(p * Math.PI / 4) * d * 1.5);
      }
    } else c.arc(x, y, r, 0, 2 * Math.PI);
    c.fill();
  }
  c.fillStyle = '#d5e9dd';
  c.beginPath();
  c.moveTo(0, 690);
  c.bezierCurveTo(380, 855, 900, 805, 1400, 707);
  c.lineTo(1400, 900);
  c.lineTo(0, 900);
  c.fill();
  for (const side of [0, 1]) {
    c.save();
    if (side) { c.translate(1400, 0); c.scale(-1, 1); }
    for (const [x, h, color] of [[150, 244, '#256362'], [255, 139, '#307070'], [54, 390, '#123e42'], [173, 183, '#124948']] as const) {
      for (let i = 0; i < 4; i++) {
        const y = 834 - h + i * h * .18;
        const w = h * (.13 + i * .048);
        c.fillStyle = color;
        c.beginPath();
        c.moveTo(x, y);
        c.lineTo(x + w, y + h * .46);
        c.lineTo(x - w, y + h * .46);
        c.fill();
        c.fillStyle = gold;
        c.beginPath();
        c.arc(x + (i % 2 ? -.52 : .28) * w, y + h * .32, 4, 0, Math.PI * 2);
        c.fill();
      }
    }
    c.restore();
  }
  c.fillStyle = cream;
  c.beginPath();
  c.moveTo(0, 797);
  c.bezierCurveTo(370, 867, 900, 731, 1400, 813);
  c.lineTo(1400, 900);
  c.lineTo(0, 900);
  c.fill();
}

export async function paintPostcard(canvas: HTMLCanvasElement, scene: Scene): Promise<Blob> {
  canvas.width = 1400;
  canvas.height = 900;
  const c = canvas.getContext('2d');
  if (!c) throw Error('Failed to obtain postcard canvas');
  const pictures = new Map<number, HTMLImageElement>();
  const loading = scene.guests.map(async (guest, index) => {
    const image = await portrait(guest.avatar).catch(() => undefined);
    if (image) pictures.set(index, image);
  });
  // Keep the portraits already decoded if one download stalls.
  let timer: ReturnType<typeof setTimeout> | undefined;
  await Promise.race([
    Promise.all(loading),
    new Promise<void>(resolve => { timer = setTimeout(resolve, 4500); }),
  ]);
  clearTimeout(timer);
  night(c);
  c.textAlign = 'center';
  c.textBaseline = 'middle';
  c.fillStyle = gold;
  c.font = 'italic bold 90px Georgia, serif';
  c.fillText(scene.title, 700, 92, 1020);
  c.fillStyle = cream;
  c.font = 'normal 600 39px "Segoe UI", sans-serif';
  c.fillText(fitLabel(c, scene.room, 990), 700, 178);
  const count = scene.guests.length;
  const columns = Math.min(count, Math.ceil(Math.sqrt(count * 1.65)));
  const rows = Math.ceil(count / columns);
  const size = Math.min(308, 1080 / columns, 486 / rows);
  const r = size * .342;
  scene.guests.forEach((guest, i) => {
    const row = Math.floor(i / columns);
    const across = Math.min(columns, count - row * columns);
    const x = 700 + (i % columns - (across - 1) / 2) * (1080 / columns);
    const y = 457 + (row - (rows - 1) / 2 - .09) * size;
    c.save();
    c.beginPath();
    c.arc(x, y, r, 0, Math.PI * 2);
    c.strokeStyle = gold;
    c.lineWidth = r * .095;
    c.stroke();
    c.clip();
    c.fillStyle = colors[avatarColor(guest.id) - 1];
    c.fillRect(x - r, y - r, 2 * r, 2 * r);
    const image = pictures.get(i);
    if (image) {
      const d = Math.min(image.naturalWidth, image.naturalHeight);
      c.drawImage(image, (image.naturalWidth - d) / 2, (image.naturalHeight - d) / 2, d, d, x - r, y - r, 2 * r, 2 * r);
    } else {
      c.fillStyle = cream;
      c.font = 'bold ' + r + 'px "Segoe UI", sans-serif';
      c.fillText(initialOf(guest.name), x, y, 1.65 * r);
    }
    c.restore();
    c.fillStyle = cream;
    c.font = 'normal 600 ' + Math.min(36, size * .155) + 'px "Segoe UI", sans-serif';
    c.fillText(fitLabel(c, guest.name, 1010 / columns), x, y + size * .47);
  });
  c.fillStyle = cream;
  c.font = 'normal 32px Georgia, serif';
  c.fillText(scene.date, 700, 743);
  c.fillStyle = '#17464a';
  c.font = 'bold 28px Georgia, serif';
  c.fillText('FinchSpeak', 700, 856);
  return new Promise((resolve, reject) => canvas.toBlob(
    blob => blob?.size ? resolve(blob) : reject(Error('Failed to encode postcard PNG')), 'image/png'));
}
