package io.canonic.testrun.pointer;

import android.os.SystemClock;
import android.view.InputDevice;
import android.view.InputEvent;
import android.view.KeyEvent;
import android.view.MotionEvent;
import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.nio.charset.StandardCharsets;
import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

/** Plays one planned mouse action or swipe. Never leaves a button or finger down. */
public final class Main {
    /** Modes of injectInputEvent: return at once, or after the app handled the event. */
    private static final int QUEUED = 0;
    private static final int HANDLED = 2;
    /** Android scrolls by this many density-independent pixels for each wheel notch. */
    private static final float NOTCH = 64;
    /** In the order of the plan's modifier bits. */
    private static final int[] META = {
        KeyEvent.META_SHIFT_ON | KeyEvent.META_SHIFT_LEFT_ON,
        KeyEvent.META_CTRL_ON | KeyEvent.META_CTRL_LEFT_ON,
        KeyEvent.META_ALT_ON | KeyEvent.META_ALT_LEFT_ON,
        KeyEvent.META_META_ON | KeyEvent.META_META_LEFT_ON
    };

    private static volatile Main player;

    private final Object manager;
    private final Method inject;
    private final JSONObject plan;
    private final boolean mouse;
    private final int source;
    private final int device;
    private final float width;
    private final float height;
    private final MotionEvent.PointerProperties[] pointer = {new MotionEvent.PointerProperties()};
    private final MotionEvent.PointerCoords[] coords = {new MotionEvent.PointerCoords()};
    private boolean sent;
    /** When the button or finger went down, or 0. The watchdog reads it too. */
    private volatile long down;
    private volatile int buttons;
    private int meta;

    private Main(JSONObject plan) throws ReflectiveOperationException, JSONException {
        this.plan = plan;
        manager = manager();
        inject = manager.getClass().getMethod("injectInputEvent", InputEvent.class, int.class);
        mouse = "mouse".equals(plan.getString("tool"));
        source = mouse ? InputDevice.SOURCE_MOUSE : InputDevice.SOURCE_TOUCHSCREEN;
        device = device(source);
        JSONArray size = plan.getJSONArray("size");
        width = size.getInt(0) - 1;
        height = size.getInt(1) - 1;
        pointer[0].id = 0;
        pointer[0].toolType = mouse ? MotionEvent.TOOL_TYPE_MOUSE : MotionEvent.TOOL_TYPE_FINGER;
        coords[0].size = 1;
    }

    /** Newer versions moved the method to another class. */
    private static Object manager() throws ReflectiveOperationException {
        Class<?> owner;
        try {
            owner = Class.forName("android.hardware.input.InputManagerGlobal");
        } catch (ClassNotFoundException older) {
            owner = Class.forName("android.hardware.input.InputManager");
        }
        return owner.getMethod("getInstance").invoke(null);
    }

    /** A connected device of this kind, or the virtual one. */
    private static int device(int source) {
        for (int id : InputDevice.getDeviceIds()) {
            InputDevice candidate = InputDevice.getDevice(id);
            if (candidate != null && candidate.supportsSource(source)) return id;
        }
        return 0;
    }

    private void send(int action, int button, int mode) throws ReflectiveOperationException {
        long now = SystemClock.uptimeMillis();
        coords[0].pressure = down == 0 ? 0 : 1;
        MotionEvent event = MotionEvent.obtain(down == 0 ? now : down, now, action, 1, pointer,
                coords, meta, buttons, 1, 1, device, 0, source, 0);
        try {
            if (button != 0) {
                MotionEvent.class.getMethod("setActionButton", int.class).invoke(event, button);
            }
            Object accepted = inject.invoke(manager, event, mode);
            sent = true;
            if (!Boolean.TRUE.equals(accepted)) throw new IllegalStateException();
        } catch (InvocationTargetException failure) {
            // Android checks the permission before it queues anything.
            if (!(failure.getCause() instanceof SecurityException)) sent = true;
            throw failure;
        } finally {
            event.recycle();
        }
    }

    private void at(JSONArray step) throws JSONException {
        coords[0].x = Math.round(step.getDouble(1) * width);
        coords[0].y = Math.round(step.getDouble(2) * height);
    }

    /** When late, go on from where the pointer should be by now. */
    private void follow(JSONArray way, int action, long began) throws Exception {
        for (int i = 0; i < way.length(); i++) {
            long wait = due(way, i, began) - SystemClock.uptimeMillis();
            if (wait > 0) Thread.sleep(wait);
            boolean last = i + 1 == way.length();
            if (!last && due(way, i + 1, began) <= SystemClock.uptimeMillis()) continue;
            at(way.getJSONArray(i));
            send(action, 0, last ? HANDLED : QUEUED);
        }
    }

    private static long due(JSONArray way, int index, long began) throws JSONException {
        return began + Math.round(way.getJSONArray(index).getDouble(0) * 1000);
    }

    private void press(int button) throws ReflectiveOperationException {
        down = SystemClock.uptimeMillis();
        buttons = button;
        send(MotionEvent.ACTION_DOWN, 0, HANDLED);
        if (mouse) send(MotionEvent.ACTION_BUTTON_PRESS, button, HANDLED);
    }

    private void release(int button) throws ReflectiveOperationException {
        buttons = 0;
        if (mouse) send(MotionEvent.ACTION_BUTTON_RELEASE, button, HANDLED);
        send(MotionEvent.ACTION_UP, 0, HANDLED);
        down = 0;
        if (mouse) send(MotionEvent.ACTION_HOVER_MOVE, 0, HANDLED);
    }

    private static int button(String name) {
        switch (name) {
            case "left": return MotionEvent.BUTTON_PRIMARY;
            case "right": return MotionEvent.BUTTON_SECONDARY;
            case "middle": return MotionEvent.BUTTON_TERTIARY;
            default: throw new IllegalArgumentException();
        }
    }

    private void scroll(float dx, float dy) throws Exception {
        int events = (int) Math.ceil(Math.max(Math.abs(dx), Math.abs(dy)) / NOTCH);
        for (int i = 0; i < events; i++) {
            if (i > 0) Thread.sleep(8);
            // Android's wheel turns up for positive values.
            coords[0].setAxisValue(MotionEvent.AXIS_HSCROLL, dx / NOTCH / events);
            coords[0].setAxisValue(MotionEvent.AXIS_VSCROLL, -dy / NOTCH / events);
            send(MotionEvent.ACTION_SCROLL, 0, i + 1 == events ? HANDLED : QUEUED);
        }
    }

    private void play() throws Exception {
        JSONArray travel = plan.getJSONArray("travel");
        if (mouse) follow(travel, MotionEvent.ACTION_HOVER_MOVE, SystemClock.uptimeMillis());
        else at(travel.getJSONArray(travel.length() - 1));
        JSONObject press = plan.optJSONObject("press");
        if (press != null) {
            int button = mouse ? button(press.getString("button")) : 0;
            int modifiers = press.getInt("modifiers");
            for (int bit = 0; bit < META.length; bit++) {
                if ((modifiers & 1 << bit) != 0) meta |= META[bit];
            }
            JSONArray drag = plan.getJSONArray("drag");
            for (int count = press.getInt("count"); count > 0; count--) {
                press(button);
                if (drag.length() == 0) Thread.sleep(40);
                // An app that is slow to handle the press doesn't make the drag longer.
                else follow(drag, MotionEvent.ACTION_MOVE, down);
                release(button);
                // Android takes closer clicks for a bounce, not for a double click.
                if (count > 1) Thread.sleep(80);
            }
        }
        JSONArray scroll = plan.optJSONArray("scroll");
        if (scroll != null) scroll(scroll.getInt(0), scroll.getInt(1));
    }

    /** Let go without completing a click or a drop, and without waiting for the app. */
    private void cancel() {
        if (down == 0) return;
        buttons = 0;
        try {
            send(MotionEvent.ACTION_CANCEL, 0, QUEUED);
        } catch (Throwable unavailable) {
            // The outcome is already reported as unknown.
        }
    }

    private static String read() throws IOException {
        ByteArrayOutputStream input = new ByteArrayOutputStream();
        byte[] buffer = new byte[4096];
        int bytes;
        while ((bytes = System.in.read(buffer)) != -1) {
            input.write(buffer, 0, bytes);
            if (input.size() > 524288) throw new IllegalArgumentException();
        }
        return new String(input.toByteArray(), StandardCharsets.UTF_8);
    }

    public static void main(String[] args) {
        // Sending waits for the app. The longest plan takes about 12 seconds.
        Thread watchdog = new Thread(new Runnable() {
            @Override public void run() {
                try { Thread.sleep(20000); } catch (InterruptedException ignored) { }
                Main stuck = player;
                if (stuck != null) stuck.cancel();
                System.exit(124);
            }
        }, "TestrunPointerDeadline");
        watchdog.setDaemon(true);
        watchdog.start();
        String result = "{\"version\":1,\"completed\":true}";
        try {
            player = new Main(new JSONObject(read()));
            player.play();
        } catch (Throwable failure) {
            // Never publish exception text.
            boolean sent = player != null && player.sent;
            result = "{\"version\":1,\"code\":\""
                    + (sent ? "OUTCOME_UNKNOWN" : "CAPABILITY_UNAVAILABLE") + "\"}";
            if (player != null) player.cancel();
        }
        System.out.println(result);
        System.out.flush();
        System.exit(0);
    }
}
