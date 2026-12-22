const LATTICE = 4096;
const OCTAVES = 4;
const FALLOFF = 0.2;
const MICE = 32;
const BASE = 400;
export function makeNoise(rand = Math.random) {
    const lattice = Float64Array.from({ length: LATTICE }, () => rand());
    return (x) => {
        let xi = Math.floor(x);
        let xf = x - xi;
        let r = 0;
        let amp = 0.5;
        for (let o = 0; o < OCTAVES; o++) {
            const ease = 0.5 * (1 - Math.cos(xf * Math.PI));
            const a = lattice[xi & (LATTICE - 1)];
            r += (a + ease * (lattice[(xi + 1) & (LATTICE - 1)] - a)) * amp;
            amp *= FALLOFF;
            xi <<= 1;
            xf *= 2;
            if (xf >= 1) {
                xi++;
                xf--;
            }
        }
        return r;
    };
}
const ARROW = [[0, 0], [0, 17], [4, 13], [7, 20], [10, 19], [7, 12], [12, 12]];
function mouse(g, x, y, s, fill, line) {
    g.beginPath();
    for (const [i, [ax, ay]] of ARROW.entries()) {
        if (i === 0)
            g.moveTo(x + ax * s, y + ay * s);
        else
            g.lineTo(x + ax * s, y + ay * s);
    }
    g.closePath();
    g.fillStyle = fill;
    g.strokeStyle = line;
    g.fill();
    g.stroke();
}
export function mouseStudy(canvas) {
    const g = canvas.getContext('2d');
    if (!g)
        return () => { };
    const noise = makeNoise();
    const still = typeof matchMedia === 'function' && matchMedia('(prefers-reduced-motion: reduce)').matches;
    let t = 0;
    let last = 0;
    let frame = 0;
    let w = 0;
    let h = 0;
    const fit = () => {
        const dpr = window.devicePixelRatio || 1;
        w = canvas.clientWidth;
        h = canvas.clientHeight;
        canvas.width = Math.round(w * dpr);
        canvas.height = Math.round(h * dpr);
        g.setTransform(dpr, 0, 0, dpr, 0, 0);
    };
    const draw = () => {
        const css = getComputedStyle(canvas);
        const paper = css.getPropertyValue('--paper').trim() || '#000';
        const ink = css.getPropertyValue('--ink').trim() || '#fff';
        const s = Math.min(3, Math.max(1, Math.min(w, h) / BASE));
        const at = t + Math.sin(t) / 3;
        g.fillStyle = paper;
        g.fillRect(0, 0, w, h);
        g.lineWidth = 1.2 * s;
        g.lineJoin = 'round';
        for (let i = 0; i <= MICE; i++) {
            const lead = i === MICE;
            mouse(g, noise(100 + at + i / 16) * w * 1.5, noise(at + i / 16) * h * 1.5, s, lead ? ink : paper, lead ? paper : ink);
        }
    };
    const tick = (now) => {
        if (last)
            t += 0.006 * Math.min(4, (now - last) / (1000 / 60));
        last = now;
        draw();
        frame = requestAnimationFrame(tick);
    };
    const onResize = () => { fit(); draw(); };
    fit();
    window.addEventListener('resize', onResize);
    if (still) {
        t = 4;
        draw();
    }
    else
        frame = requestAnimationFrame(tick);
    return () => {
        cancelAnimationFrame(frame);
        window.removeEventListener('resize', onResize);
    };
}
