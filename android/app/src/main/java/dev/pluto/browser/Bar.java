package dev.pluto.browser;

import android.annotation.SuppressLint;
import android.net.Uri;
import android.text.InputType;
import android.text.TextUtils;
import android.util.TypedValue;
import android.view.Gravity;
import android.view.MotionEvent;
import android.view.View;
import android.view.ViewConfiguration;
import android.view.ViewGroup;
import android.view.inputmethod.EditorInfo;
import android.widget.EditText;
import android.widget.FrameLayout;
import android.widget.ImageButton;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.Switch;
import android.widget.TextView;

import org.json.JSONArray;
import org.json.JSONException;

import java.util.List;
import java.util.function.Consumer;

/**
 * The glass islands. A phone has no pointer to move to the top edge, so they are at the bottom, within reach of a
 * thumb: scrolling down or swiping them down sends them away, scrolling up or touching the nub brings them back.
 */
final class Bar {
    interface Actions {
        Tab active();
        List<Tab> tabs();
        void pick(Tab tab);
        void close(Tab tab);
        void newTab();
        void go(String typed);
        void reload();
        void forward();
        void share();
        void copyAddress();
        void setDesktop(boolean on);
        void clearData();
        boolean isDefault();
        void becomeDefault();
    }

    private enum Panel { NONE, TABS, GUARD, MENU, SUGGESTIONS }

    private static final int HEIGHT = 48;
    private static final int GAP = 8;

    private final MainActivity activity;
    private final Actions actions;
    private final FrameLayout stage;
    private final Row row;
    private final View nub;
    private final View scrim;
    private final ScrollView panel;
    private final LinearLayout list;
    private final FrameLayout addressIsland;
    private final TextView address;
    private final EditText field;
    private final ImageButton reload;
    private final View progress;
    private final TextView shield;
    private final TextView count;
    private final View menu;

    private Panel open = Panel.NONE;
    private boolean shown = true;
    private boolean editing;
    private int travelled;

    Bar(MainActivity activity, FrameLayout frame, FrameLayout stage, Actions actions) {
        this.activity = activity;
        this.stage = stage;
        this.actions = actions;

        nub = new View(activity);
        nub.setBackgroundResource(R.drawable.nub);
        nub.setContentDescription("Show the bar");
        nub.setOnClickListener(v -> show());
        nub.setVisibility(View.GONE);
        frame.addView(nub, new FrameLayout.LayoutParams(dp(120), dp(24), Gravity.BOTTOM | Gravity.CENTER_HORIZONTAL));

        scrim = new View(activity);
        scrim.setBackgroundColor(0x66020204);
        scrim.setContentDescription("Close");
        scrim.setOnClickListener(v -> closeOpen());
        scrim.setVisibility(View.GONE);
        frame.addView(scrim, new FrameLayout.LayoutParams(-1, -1));

        list = new LinearLayout(activity);
        list.setOrientation(LinearLayout.VERTICAL);
        list.setPadding(dp(6), dp(6), dp(6), dp(6));
        panel = new ScrollView(activity) {
            /** As tall as it needs to be, but never over the whole page. */
            @Override protected void onMeasure(int width, int height) {
                int most = (int) (MeasureSpec.getSize(height) * .75);
                super.onMeasure(width, MeasureSpec.makeMeasureSpec(most, MeasureSpec.AT_MOST));
            }
        };
        panel.setBackgroundResource(R.drawable.glass);
        panel.setClipToOutline(true);
        panel.setVisibility(View.GONE);
        panel.addView(list);
        FrameLayout.LayoutParams above = new FrameLayout.LayoutParams(-1, -2, Gravity.BOTTOM);
        above.setMargins(dp(GAP), dp(GAP), dp(GAP), dp(HEIGHT + 2 * GAP));
        frame.addView(panel, above);

        row = new Row(activity);
        row.setPadding(dp(GAP), 0, dp(GAP), dp(GAP));

        address = text("", 15, R.color.ink);
        address.setGravity(Gravity.CENTER_VERTICAL);
        address.setPadding(dp(14), 0, dp(4), 0);
        address.setSingleLine();
        // The end of a host says whose site it is.
        address.setEllipsize(TextUtils.TruncateAt.START);
        address.setOnClickListener(v -> edit());
        reload = new ImageButton(activity);
        reload.setBackground(ripple());
        reload.setOnClickListener(v -> actions.reload());
        LinearLayout reading = new LinearLayout(activity);
        reading.addView(address, new LinearLayout.LayoutParams(0, -1, 1));
        reading.addView(reload, new LinearLayout.LayoutParams(dp(44), -1));

        field = new EditText(activity);
        field.setBackground(null);
        field.setTextColor(activity.getColor(R.color.ink));
        field.setHintTextColor(activity.getColor(R.color.ink_2));
        field.setHint("Search or address");
        field.setTextSize(TypedValue.COMPLEX_UNIT_SP, 16);
        field.setPadding(dp(14), 0, dp(14), 0);
        field.setSingleLine();
        field.setSelectAllOnFocus(true);
        field.setInputType(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_URI);
        field.setImeOptions(EditorInfo.IME_ACTION_GO | EditorInfo.IME_FLAG_NO_EXTRACT_UI);
        field.setVisibility(View.GONE);
        field.addTextChangedListener(MainActivity.typed(() -> { if (editing) fill(Panel.SUGGESTIONS); }));
        field.setOnEditorActionListener((v, action, key) -> {
            // A hardware Enter arrives here twice, going down and coming up.
            if (key != null && key.getAction() != android.view.KeyEvent.ACTION_DOWN) return true;
            String typed = field.getText().toString();
            closeOpen();
            actions.go(typed);
            return true;
        });

        progress = new View(activity);
        progress.setBackgroundColor(activity.getColor(R.color.lime));
        progress.setPivotX(0);

        addressIsland = new FrameLayout(activity);
        addressIsland.setBackgroundResource(R.drawable.glass);
        addressIsland.setClipToOutline(true);
        addressIsland.addView(reading, new FrameLayout.LayoutParams(-1, -1));
        addressIsland.addView(field, new FrameLayout.LayoutParams(-1, -1));
        addressIsland.addView(progress, new FrameLayout.LayoutParams(-1, dp(2), Gravity.BOTTOM));
        row.addView(addressIsland, new LinearLayout.LayoutParams(0, dp(HEIGHT), 1));

        shield = island(R.drawable.ic_shield, Panel.GUARD);
        count = island(R.drawable.ic_tabs, Panel.TABS);
        menu = island(R.drawable.ic_menu, Panel.MENU);
        menu.setContentDescription("Menu");
        frame.addView(row, new FrameLayout.LayoutParams(-1, -2, Gravity.BOTTOM));
        reserve();
    }

    // ---------- Coming and going ----------

    private boolean stays() { return Core.alwaysShowBar(); }

    /** With the bar always shown, the page ends above it. */
    private void reserve() {
        stage.setPadding(0, 0, 0, stays() ? dp(HEIGHT + 2 * GAP) : 0);
    }

    void scrolled(int y, int by) {
        if (open != Panel.NONE || editing || by == 0) return;
        travelled = Integer.signum(by) == Integer.signum(travelled) ? travelled + by : by;
        if (y <= 0 || travelled < -dp(32)) show();
        else if (travelled > dp(32)) hide();
    }

    void show() {
        travelled = 0;
        if (shown) return;
        shown = true;
        nub.setVisibility(View.GONE);
        row.setVisibility(View.VISIBLE);
        row.animate().translationY(0).alpha(1).setDuration(180).withEndAction(null);
    }

    private void hide() {
        travelled = 0;
        if (!shown || stays()) return;
        shown = false;
        row.animate().translationY(dp(HEIGHT + 2 * GAP)).alpha(0).setDuration(180).withEndAction(() -> {
            row.setVisibility(View.INVISIBLE);
            nub.setVisibility(View.VISIBLE);
        });
    }

    /** The islands' row. A swipe down anywhere on it, buttons included, puts it away. */
    private final class Row extends LinearLayout {
        private final int slop;
        private float x, y;
        Row(MainActivity activity) {
            super(activity);
            slop = ViewConfiguration.get(activity).getScaledTouchSlop();
        }
        @Override public boolean onInterceptTouchEvent(MotionEvent event) {
            if (event.getActionMasked() == MotionEvent.ACTION_DOWN) { x = event.getX(); y = event.getY(); }
            float down = event.getY() - y;
            return !editing && !stays() && event.getActionMasked() == MotionEvent.ACTION_MOVE && down > slop && down > Math.abs(event.getX() - x);
        }
        @SuppressLint("ClickableViewAccessibility") // Scrolling the page does the same.
        @Override public boolean onTouchEvent(MotionEvent event) {
            if (event.getActionMasked() == MotionEvent.ACTION_DOWN) return false;
            closeOpen();
            hide();
            return true;
        }
    }

    // ---------- What it shows ----------

    void update() {
        Tab tab = actions.active();
        String host = tab.url.equals(Pages.START) ? null : Uri.parse(tab.url).getHost();
        boolean unsafe = tab.failed != null || tab.url.regionMatches(true, 0, "http:", 0, 5);
        if (host == null) {
            address.setText(tab.url.equals(Pages.START) ? "Search or address" : tab.title.isEmpty() ? tab.url : tab.title);
            address.setTextColor(activity.getColor(R.color.ink_2));
        } else {
            String site = host.startsWith("www.") ? host.substring(4) : host;
            address.setText(unsafe ? "Not secure · " + site : site);
            address.setTextColor(activity.getColor(unsafe ? R.color.danger : R.color.ink));
        }
        boolean loading = tab.progress < 100;
        reload.setImageResource(loading ? R.drawable.ic_x : R.drawable.ic_reload);
        reload.setContentDescription(loading ? "Stop" : "Reload");
        progress.setVisibility(loading ? View.VISIBLE : View.INVISIBLE);
        progress.setScaleX(Math.max(tab.progress, 5) / 100f);

        boolean guarding = Core.guardOn() && Core.siteProtected(tab.url);
        int blocked = tab.blocked.get();
        shield.setText(guarding && blocked > 0 ? (blocked > 99 ? "99+" : String.valueOf(blocked)) : "");
        shield.setCompoundDrawableTintList(android.content.res.ColorStateList.valueOf(activity.getColor(guarding ? R.color.guard : R.color.ink_2)));
        shield.setContentDescription(guarding ? "Magic Guard, " + blocked + " blocked" : "Magic Guard, off");
        count.setText(String.valueOf(actions.tabs().size()));
        count.setContentDescription(actions.tabs().size() + " tabs");
        if (open == Panel.TABS || open == Panel.GUARD) fill(open);
    }

    void edit() {
        close(open);
        show();
        editing = true;
        Tab tab = actions.active();
        field.setText(tab.url.equals(Pages.START) || tab.url.equals("about:blank") ? "" : tab.url);
        for (View island : new View[] {shield, count, menu, address, reload}) island.setVisibility(View.GONE);
        field.setVisibility(View.VISIBLE);
        field.requestFocus();
        field.selectAll();
        field.post(() -> activity.keyboard(field, true));
        fill(Panel.SUGGESTIONS);
    }

    /** Closes whatever is open. False if nothing was. */
    boolean closeOpen() {
        if (open == Panel.NONE && !editing) return false;
        close(open);
        return true;
    }

    private void close(Panel which) {
        if (editing) {
            editing = false;
            activity.keyboard(field, false);
            field.clearFocus();
            field.setVisibility(View.GONE);
            for (View island : new View[] {shield, count, menu, address, reload}) island.setVisibility(View.VISIBLE);
        }
        open = Panel.NONE;
        panel.setVisibility(View.GONE);
        scrim.setVisibility(View.GONE);
    }

    private void toggle(Panel which) {
        Panel was = open;
        close(open);
        if (was != which) { fill(which); panel.scrollTo(0, 0); }
    }

    // ---------- Panels ----------

    private void fill(Panel which) {
        open = which;
        list.removeAllViews();
        switch (which) {
            case TABS: tabs(); break;
            case GUARD: guard(); break;
            case MENU: menu(); break;
            case SUGGESTIONS: suggestions(); break;
            default: break;
        }
        scrim.setVisibility(View.VISIBLE);
        panel.setVisibility(list.getChildCount() > 0 ? View.VISIBLE : View.GONE);
    }

    private void tabs() {
        for (Tab tab : List.copyOf(actions.tabs())) {
            boolean start = tab.url.equals(Pages.START);
            LinearLayout entry = new LinearLayout(activity);
            TextView name = item(start ? "New tab" : tab.title.isEmpty() ? tab.url : tab.title, () -> actions.pick(tab));
            name.setSingleLine();
            name.setEllipsize(TextUtils.TruncateAt.END);
            if (tab == actions.active()) name.setTextColor(activity.getColor(R.color.lime));
            entry.addView(name, new LinearLayout.LayoutParams(0, dp(HEIGHT), 1));
            ImageButton close = new ImageButton(activity);
            close.setImageResource(R.drawable.ic_x);
            close.setBackground(ripple());
            close.setContentDescription("Close " + name.getText());
            close.setOnClickListener(v -> { actions.close(tab); fill(Panel.TABS); });
            entry.addView(close, new LinearLayout.LayoutParams(dp(HEIGHT), dp(HEIGHT)));
            list.addView(entry);
        }
        list.addView(item("+  New tab", actions::newTab));
    }

    private void guard() {
        Tab tab = actions.active();
        String site = tab.url.equals(Pages.START) ? null : Core.siteHost(tab.url);
        boolean on = Core.guardOn();
        int blocked = tab.blocked.get();
        String state = !Core.guardWorks() ? "The filter lists could not be loaded, so nothing is blocked."
            : !on ? "Magic Guard is off. Ads and trackers are not blocked."
            : blocked == 1 ? "1 ad or tracker blocked on this page" : blocked + " ads and trackers blocked on this page";
        note(state);
        // The page only changes when it loads again.
        if (on && site != null) toggleRow("Protect " + site, Core.siteProtected(tab.url), v -> { Core.setSiteProtected(tab.url, v); again(); });
        toggleRow("Magic Guard", on, v -> { Core.setGuardOn(v); again(); });
    }

    private void again() {
        actions.active().view.reload();
        update();
    }

    private void menu() {
        Tab tab = actions.active();
        if (tab.view != null && tab.view.canGoForward()) list.addView(item("Forward", actions::forward));
        if (!tab.url.equals(Pages.START)) {
            list.addView(item("Share", actions::share));
            list.addView(item("Copy address", actions::copyAddress));
            toggleRow("Desktop site", tab.desktop, on -> { close(open); actions.setDesktop(on); });
        }
        toggleRow("Always show the bar", stays(), on -> { Core.setAlwaysShowBar(on); reserve(); });
        if (!actions.isDefault()) list.addView(item("Make Pluto the default browser", actions::becomeDefault));
        list.addView(item("Clear browsing data", actions::clearData));
    }

    private void suggestions() {
        String typed = field.getText().toString();
        // Until something is typed the field holds the page's own address.
        if (typed.equals(actions.active().url)) typed = "";
        try {
            JSONArray found = new JSONArray(String.valueOf(Core.suggestions(typed)));
            for (int i = 0; i < found.length(); i++) {
                String url = found.getJSONObject(i).getString("url");
                String title = found.getJSONObject(i).optString("title");
                TextView entry = item(title.isEmpty() ? url : title + "\n" + url, () -> actions.go(url));
                entry.setMaxLines(2);
                entry.setEllipsize(TextUtils.TruncateAt.END);
                list.addView(entry);
            }
        } catch (JSONException none) {
            // Nothing to suggest.
        }
    }

    // ---------- Pieces ----------

    private int dp(int size) { return Math.round(size * activity.getResources().getDisplayMetrics().density); }

    private TextView text(String text, int size, int color) {
        TextView view = new TextView(activity);
        view.setText(text);
        view.setTextSize(TypedValue.COMPLEX_UNIT_SP, size);
        view.setTextColor(activity.getColor(color));
        return view;
    }

    private android.graphics.drawable.Drawable ripple() {
        TypedValue value = new TypedValue();
        activity.getTheme().resolveAttribute(android.R.attr.selectableItemBackground, value, true);
        return activity.getDrawable(value.resourceId);
    }

    private TextView island(int icon, Panel opens) {
        TextView view = text("", 12, R.color.lime);
        view.setTypeface(null, android.graphics.Typeface.BOLD);
        view.setGravity(Gravity.CENTER);
        view.setBackgroundResource(R.drawable.glass);
        view.setForeground(ripple());
        view.setClipToOutline(true);
        view.setMinWidth(dp(HEIGHT));
        view.setPadding(dp(13), 0, dp(13), 0);
        view.setCompoundDrawablesRelativeWithIntrinsicBounds(icon, 0, 0, 0);
        view.setOnClickListener(v -> toggle(opens));
        LinearLayout.LayoutParams at = new LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, dp(HEIGHT));
        at.setMarginStart(dp(GAP));
        row.addView(view, at);
        return view;
    }

    /** A line of a panel. Choosing it closes the panel first. */
    private TextView item(String label, Runnable then) {
        TextView view = text(label, 15, R.color.ink);
        view.setGravity(Gravity.CENTER_VERTICAL);
        view.setMinHeight(dp(HEIGHT));
        view.setPadding(dp(12), dp(4), dp(12), dp(4));
        view.setBackground(ripple());
        view.setOnClickListener(v -> { close(open); then.run(); });
        return view;
    }

    private void note(String text) {
        TextView view = text(text, 13, R.color.ink_2);
        view.setPadding(dp(12), dp(10), dp(12), dp(6));
        list.addView(view);
    }

    private void toggleRow(String label, boolean on, Consumer<Boolean> then) {
        Switch view = new Switch(activity);
        view.setText(label);
        view.setTextSize(TypedValue.COMPLEX_UNIT_SP, 15);
        view.setTextColor(activity.getColor(R.color.ink));
        view.setMinHeight(dp(HEIGHT));
        view.setPadding(dp(12), 0, dp(12), 0);
        view.setChecked(on);
        view.setOnCheckedChangeListener((v, now) -> then.accept(now));
        list.addView(view);
    }
}
