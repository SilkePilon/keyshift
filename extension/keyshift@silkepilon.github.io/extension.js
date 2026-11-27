// Keyshift top bar indicator.
//
// Panel: per tool, its logo and two slim bars (5-hour session, weekly), or
// the credit left when the tool is on an API key.
// Menu: usage and credit cards, then the sign-in choices.
//
// All logic lives in the `keyshift` binary; this renders `status --json`
// and calls `keyshift use …` / `keyshift usage`.

import GObject from 'gi://GObject';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import St from 'gi://St';
import Clutter from 'gi://Clutter';

import * as Main from 'resource:///org/gnome/shell/ui/main.js';
import * as PanelMenu from 'resource:///org/gnome/shell/ui/panelMenu.js';
import * as PopupMenu from 'resource:///org/gnome/shell/ui/popupMenu.js';
import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';

Gio._promisify(Gio.Subprocess.prototype, 'communicate_utf8_async');

const APP_ID = 'io.github.SilkePilon.Keyshift';
const PLAN_NAMES = {max: 'Max', pro: 'Pro', plus: 'Plus', team: 'Team', business: 'Business', enterprise: 'Enterprise', edu: 'Edu'};

function findBinary() {
    const candidates = [
        GLib.find_program_in_path('keyshift'),
        GLib.build_filenamev([GLib.get_home_dir(), '.local', 'bin', 'keyshift']),
        GLib.build_filenamev([GLib.get_home_dir(), '.cargo', 'bin', 'keyshift']),
        '/usr/local/bin/keyshift',
        '/usr/bin/keyshift',
    ];
    return candidates.find(p => p && GLib.file_test(p, GLib.FileTest.IS_EXECUTABLE)) ?? null;
}

async function run(argv, cancellable) {
    const proc = Gio.Subprocess.new(argv,
        Gio.SubprocessFlags.STDOUT_PIPE | Gio.SubprocessFlags.STDERR_PIPE);
    const [stdout, stderr] = await proc.communicate_utf8_async(null, cancellable);
    if (!proc.get_successful())
        throw new Error((stderr || stdout || 'keyshift failed').trim());
    return stdout;
}

// ── formatting ──────────────────────────────────────────────────────────

function duration(secs) {
    secs = Math.max(0, secs);
    const d = Math.floor(secs / 86400), h = Math.floor(secs % 86400 / 3600), m = Math.floor(secs % 3600 / 60);
    if (d > 0)
        return `${d} d ${h} h`;
    if (h > 0)
        return `${h} h ${m} min`;
    return `${Math.max(1, m)} min`;
}

function clock(ts) {
    const dt = GLib.DateTime.new_from_unix_local(ts);
    const now = GLib.DateTime.new_now_local();
    const sameDay = dt.get_year() === now.get_year() && dt.get_day_of_year() === now.get_day_of_year();
    return dt.format(sameDay ? '%H:%M' : '%a %H:%M');
}

function resets(ts, now) {
    return ts ? `Resets in ${duration(ts - now)} · ${clock(ts)}` : '';
}

/** 'normal' | 'warning' | 'critical' for a usage percentage. */
function usageLevel(pct) {
    return pct >= 90 ? 'critical' : pct >= 70 ? 'warning' : 'normal';
}

/** Level for the fraction of credit left. */
function creditLevel(frac) {
    return frac <= 0.1 ? 'critical' : frac <= 0.25 ? 'warning' : 'good';
}

// ── widgets ─────────────────────────────────────────────────────────────

/** Rounded bar: a track with a fill sized to `fraction` of its width. */
const Bar = GObject.registerClass(
class KeyshiftBar extends St.BoxLayout {
    _init(styleClass, params = {}) {
        super._init({style_class: styleClass, ...params});
        this._fill = new St.Widget({style_class: `${styleClass}-fill`, y_expand: true});
        this.add_child(this._fill);
        this._fraction = 0;
        this._level = 'normal';
        this.connect('notify::width', () => this._sync());
    }

    set(fraction, level) {
        this._fraction = Math.max(0, Math.min(1, fraction));
        this._fill.remove_style_class_name(this._level);
        this._level = level;
        this._fill.add_style_class_name(level);
        this._sync();
    }

    _sync() {
        if (!this.get_stage())
            return; // sized again once allocated
        const w = this.width;
        const px = this._fraction > 0 ? Math.max(Math.round(w * this._fraction), Math.min(w, this.height)) : 0;
        this._fill.set_width(px);
        this._fill.visible = px > 0;
    }
});

function logo(ext, tool, size = 16, extra = '') {
    return new St.Icon({
        gicon: Gio.icon_new_for_string(`${ext.path}/icons/${tool}-symbolic.svg`),
        icon_size: size,
        style_class: `ks-logo ${extra}`,
        y_align: Clutter.ActorAlign.CENTER,
    });
}

function label(text, style, params = {}) {
    return new St.Label({text, style_class: style, y_align: Clutter.ActorAlign.CENTER, ...params});
}

/** A display-only menu item. It stays "reactive" so GNOME doesn't draw it
 *  in the dimmed insensitive style, but ignores clicks and hover. */
const StaticItem = GObject.registerClass(
class KeyshiftStaticItem extends PopupMenu.PopupBaseMenuItem {
    _init(child, style = '') {
        super._init({can_focus: false, hover: false, style_class: `ks-item ${style}`});
        this.add_child(child);
    }

    activate() {}
});

function staticItem(child, style = '') {
    return new StaticItem(child, style);
}

// ── indicator ───────────────────────────────────────────────────────────

const Indicator = GObject.registerClass(
class KeyshiftIndicator extends PanelMenu.Button {
    _init(ext) {
        super._init(0.5, 'Keyshift');
        this._ext = ext;
        this._cancellable = new Gio.Cancellable();
        this._busy = false;
        this.add_style_class_name('keyshift-button');

        this._panel = new St.BoxLayout({style_class: 'ks-panel', y_align: Clutter.ActorAlign.CENTER});
        this.add_child(this._panel);
        this._panelFallback();

        this.menu.box.add_style_class_name('ks-menu');
        this.menu.connect('open-state-changed', (_m, open) => {
            if (open)
                this._refresh();
        });

        this._renderMessage('Loading…');
        this._refresh();
        this._timer = GLib.timeout_add_seconds(GLib.PRIORITY_LOW, 60, () => {
            if (!this.menu.isOpen)
                this._refresh();
            return GLib.SOURCE_CONTINUE;
        });
    }

    // ── panel ──

    _panelFallback() {
        this._panel.destroy_all_children();
        this._panel.add_child(new St.Icon({
            gicon: Gio.icon_new_for_string(`${this._ext.path}/icons/keyshift-symbolic.svg`),
            style_class: 'system-status-icon keyshift-icon',
        }));
    }

    _renderPanel(status) {
        const tools = this._visibleTools(status);
        this._panel.destroy_all_children();
        let shown = 0;
        for (const t of tools) {
            const box = new St.BoxLayout({style_class: 'ks-panel-tool', y_align: Clutter.ActorAlign.CENTER});
            box.add_child(logo(this._ext, t.tool, 14, 'ks-panel-logo'));

            const activeProfile = t.profiles.find(p => p.id === t.active);
            if (t.mode !== 'subscription') {
                // Paying per token: show what's left (or just a key).
                const credit = activeProfile?.credit;
                if (credit?.checked && !credit.error) {
                    box.add_child(label(credit.left, 'ks-panel-money'));
                } else {
                    box.add_child(new St.Icon({
                        gicon: Gio.icon_new_for_string(`${this._ext.path}/icons/keyshift-symbolic.svg`),
                        icon_size: 14,
                        style_class: 'ks-panel-key',
                    }));
                }
            } else if (t.usage && (t.usage.session || t.usage.weekly)) {
                const bars = new St.BoxLayout({orientation: Clutter.Orientation.VERTICAL, style_class: 'ks-panel-bars', y_align: Clutter.ActorAlign.CENTER});
                for (const w of [t.usage.session, t.usage.weekly]) {
                    const bar = new Bar('ks-pbar');
                    const pct = t.usage.limit_reached ? 100 : (w?.pct ?? 0);
                    bar.set(pct / 100, usageLevel(pct));
                    bars.add_child(bar);
                }
                box.add_child(bars);
            } else {
                continue; // nothing useful to show for this tool
            }
            this._panel.add_child(box);
            shown++;
        }
        if (shown === 0)
            this._panelFallback();

        // Tooltip-ish accessible name for screen readers.
        this.accessible_name = tools.map(t => `${t.name}: ${this._summary(t)}`).join('; ') || 'Keyshift';
    }

    _summary(t) {
        if (t.mode !== 'subscription') {
            const p = t.profiles.find(x => x.id === t.active);
            return p ? `API key ${p.name}${p.credit?.left ? `, ${p.credit.left} left` : ''}` : 'API key';
        }
        if (!t.usage)
            return 'subscription';
        return `session ${t.usage.session?.pct ?? '?'}%, weekly ${t.usage.weekly?.pct ?? '?'}%`;
    }

    _visibleTools(status) {
        return status.tools.filter(t => t.installed || t.profiles.length > 0 || t.mode !== 'subscription' || t.signed_in);
    }

    // ── menu ──

    _renderMessage(text) {
        this.menu.removeAll();
        this.menu.addMenuItem(new PopupMenu.PopupMenuItem(text, {reactive: false}));
        this._addFooter();
    }

    _addFooter() {
        this.menu.addMenuItem(new PopupMenu.PopupSeparatorMenuItem());
        const refresh = new PopupMenu.PopupImageMenuItem('Refresh Usage', 'view-refresh-symbolic');
        refresh.connect('activate', () => this._refresh(true));
        this.menu.addMenuItem(refresh);
        const open = new PopupMenu.PopupImageMenuItem('Keyshift Settings', 'emblem-system-symbolic');
        open.connect('activate', () => this._openApp());
        this.menu.addMenuItem(open);
    }

    _openApp() {
        const info = Gio.DesktopAppInfo.new(`${APP_ID}.desktop`);
        if (info) {
            info.launch([], global.create_app_launch_context(0, -1));
            return;
        }
        const bin = findBinary();
        if (bin)
            GLib.spawn_async(null, [bin], null, GLib.SpawnFlags.DEFAULT, null);
    }

    async _refresh(network = false) {
        const bin = findBinary();
        if (!bin) {
            this._renderMessage('Keyshift is not installed');
            return;
        }
        try {
            if (network)
                await run([bin, 'usage'], this._cancellable);
            const status = JSON.parse(await run([bin, 'status', '--json'], this._cancellable));
            this._renderPanel(status);
            this._render(bin, status);
        } catch (e) {
            if (e.matches?.(Gio.IOErrorEnum, Gio.IOErrorEnum.CANCELLED))
                return;
            this._renderMessage('Couldn’t read status');
            console.error(`Keyshift: ${e.message}`);
        }
    }

    _render(bin, status) {
        this.menu.removeAll();
        const now = status.now ?? Math.floor(Date.now() / 1000);
        const tools = this._visibleTools(status);
        if (tools.length === 0) {
            this._renderMessage('Neither Claude Code nor Codex is set up');
            return;
        }

        tools.forEach((t, i) => {
            if (i > 0)
                this.menu.addMenuItem(new PopupMenu.PopupSeparatorMenuItem());
            this._addToolCard(t, now);
            this._addCreditCards(t, now);
            this._addChoices(bin, t);
        });
        this._addFooter();
    }

    _addToolCard(t, now) {
        const card = new St.BoxLayout({orientation: Clutter.Orientation.VERTICAL, style_class: 'ks-card', x_expand: true});

        // Header: logo, name, mode chip
        const head = new St.BoxLayout({style_class: 'ks-card-head'});
        head.add_child(logo(this._ext, t.tool, 18, 'ks-card-logo'));
        head.add_child(label(t.name, 'ks-card-title', {x_expand: true}));
        let chip;
        if (t.mode === 'subscription')
            chip = t.signed_in ? (PLAN_NAMES[t.plan] ?? 'Subscription') : 'Signed out';
        else
            chip = t.profiles.find(p => p.id === t.active)?.name ?? 'API key';
        if (t.auto && t.mode !== 'subscription')
            chip += ' · auto';
        head.add_child(label(chip, 'ks-chip'));
        card.add_child(head);

        // Usage meters
        const u = t.usage;
        if (u?.limit_reached)
            card.add_child(label(`Limit reached · ${resets(u.limit_resets_at, now)}`, 'ks-alert'));
        if (u && (u.session || u.weekly)) {
            for (const [name, w] of [['Session', u.session], ['Weekly', u.weekly]]) {
                if (!w)
                    continue;
                const row = new St.BoxLayout({style_class: 'ks-meter'});
                row.add_child(label(name, 'ks-meter-name'));
                const bar = new Bar('ks-mbar', {x_expand: true, y_align: Clutter.ActorAlign.CENTER});
                bar.set(w.pct / 100, usageLevel(w.pct));
                row.add_child(bar);
                row.add_child(label(`${w.pct}%`, 'ks-meter-pct'));
                card.add_child(row);
                if (w.resets_at)
                    card.add_child(label(resets(w.resets_at, now), 'ks-sub ks-indent'));
            }
            if (t.mode !== 'subscription')
                card.add_child(label('Subscription usage · not in use right now', 'ks-sub'));
        } else if (t.mode === 'subscription' && t.signed_in) {
            card.add_child(label(t.tool === 'codex' ? 'Usage appears after your next Codex session' : 'No usage data yet', 'ks-sub'));
        }

        if (t.auto?.resume_at && t.mode !== 'subscription')
            card.add_child(label(`Back on subscription at ${clock(t.auto.resume_at)}`, 'ks-sub'));

        this.menu.addMenuItem(staticItem(card));
    }

    _addCreditCards(t, now) {
        for (const p of t.profiles) {
            const c = p.credit;
            if (!c)
                continue;
            const card = new St.BoxLayout({orientation: Clutter.Orientation.VERTICAL, style_class: 'ks-card ks-credit', x_expand: true});
            const head = new St.BoxLayout({style_class: 'ks-card-head'});
            head.add_child(new St.Icon({
                gicon: Gio.icon_new_for_string(`${this._ext.path}/icons/keyshift-symbolic.svg`),
                icon_size: 16,
                style_class: 'ks-card-logo',
                y_align: Clutter.ActorAlign.CENTER,
            }));
            head.add_child(label(p.name, 'ks-card-title', {x_expand: true}));
            if (c.error)
                head.add_child(label('Unavailable', 'ks-chip'));
            else if (c.checked)
                head.add_child(label(`${c.left} left`, 'ks-money'));
            else
                head.add_child(label('Checking…', 'ks-chip'));
            card.add_child(head);

            if (c.error) {
                card.add_child(label(c.error, 'ks-sub ks-wrap'));
            } else if (c.checked) {
                const bar = new Bar('ks-mbar', {x_expand: true});
                bar.set(c.fraction, creditLevel(c.fraction));
                card.add_child(bar);
                card.add_child(label(`Spent ${c.spent} of ${c.balance} since ${clock(c.since)}`, 'ks-sub'));
                if (c.per_day) {
                    const runway = c.runway_days !== null && c.runway_days !== undefined
                        ? ` · lasts ~${c.runway_days} ${c.runway_days === 1 ? 'day' : 'days'}` : '';
                    card.add_child(label(`≈ ${c.per_day} per day${runway}`, 'ks-sub'));
                }
                if (c.data_as_of)
                    card.add_child(label(`Billing data as of ${clock(c.data_as_of)}`, 'ks-sub ks-faint'));
            }
            this.menu.addMenuItem(staticItem(card));
        }
    }

    _addChoices(bin, t) {
        this._addChoice(bin, t, 'subscription', 'Subscription',
            t.mode === 'subscription' && !t.signed_in ? 'not signed in' : null,
            t.mode === 'subscription');
        if (t.mode === 'external') {
            const item = new PopupMenu.PopupMenuItem('Unmanaged API key', {reactive: false});
            item.setOrnament(PopupMenu.Ornament.CHECK);
            this.menu.addMenuItem(item);
        }
        for (const p of t.profiles)
            this._addChoice(bin, t, p.id, p.name, p.masked, t.active === p.id);
    }

    _addChoice(bin, tool, target, text, detail, active) {
        const item = new PopupMenu.PopupMenuItem(text);
        if (detail) {
            item.add_child(label(detail, 'ks-detail', {x_expand: true, x_align: Clutter.ActorAlign.END}));
        }
        item.setOrnament(active ? PopupMenu.Ornament.CHECK : PopupMenu.Ornament.NONE);
        item.connect('activate', () => {
            if (!active)
                this._switch(bin, tool.tool, target);
        });
        this.menu.addMenuItem(item);
    }

    async _switch(bin, tool, target) {
        if (this._busy)
            return;
        this._busy = true;
        try {
            await run([bin, 'use', tool, target], this._cancellable);
        } catch (e) {
            if (!e.matches?.(Gio.IOErrorEnum, Gio.IOErrorEnum.CANCELLED))
                Main.notifyError('Keyshift', e.message);
        } finally {
            this._busy = false;
        }
        this._refresh();
    }

    destroy() {
        if (this._timer) {
            GLib.source_remove(this._timer);
            this._timer = 0;
        }
        this._cancellable.cancel();
        super.destroy();
    }
});

export default class KeyshiftExtension extends Extension {
    enable() {
        this._indicator = new Indicator(this);
        Main.panel.addToStatusArea(this.uuid, this._indicator);
    }

    disable() {
        this._indicator?.destroy();
        this._indicator = null;
    }
}
