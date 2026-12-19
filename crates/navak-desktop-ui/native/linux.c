#include "window.h"
#include <gtk/gtk.h>
#include <stdio.h>
#include <string.h>

typedef struct {
    GMainLoop *loop;
    GtkWindow *window;
    GtkWidget *choose, *project, *entry, *send, *stop, *reset, *view;
    char *folder;
    guint timer, smoke_timer;
    int smoke, turns, result;
} Window;

static void append(Window *w, const char *role, const char *body) {
    GtkTextBuffer *buffer = gtk_text_view_get_buffer(GTK_TEXT_VIEW(w->view));
    GtkTextIter end;
    gtk_text_buffer_get_end_iter(buffer, &end);
    gchar *line = g_strdup_printf("%s\n%s\n\n", role, body);
    gtk_text_buffer_insert(buffer, &end, line, -1);
    g_free(line);
    gtk_text_view_scroll_to_iter(GTK_TEXT_VIEW(w->view), &end, 0, FALSE, 0, 0);
}

static void controls(Window *w, gboolean busy) {
    gtk_widget_set_sensitive(w->choose, !busy);
    gtk_widget_set_sensitive(w->reset, !busy && w->folder != NULL);
    gtk_widget_set_sensitive(w->entry, !busy && w->folder != NULL);
    gtk_widget_set_sensitive(w->send, !busy && w->folder != NULL);
    gtk_widget_set_sensitive(w->stop, busy);
}

static void reset(GtkWidget *sender, gpointer data) {
    (void)sender;
    Window *w = data;
    navak_clear();
    GtkTextBuffer *buffer = gtk_text_view_get_buffer(GTK_TEXT_VIEW(w->view));
    gtk_text_buffer_set_text(buffer, "", 0);
    gtk_widget_grab_focus(w->entry);
}

static void selected(GObject *dialog, GAsyncResult *res, gpointer data) {
    Window *w = data;
    g_autoptr(GError) error = NULL;
    GFile *file = gtk_file_dialog_select_folder_finish(GTK_FILE_DIALOG(dialog), res, &error);
    if (file) {
        char *path = g_file_get_path(file);
        if (path) {
            g_free(w->folder);
            w->folder = path;
            g_autofree char *name = g_filename_display_name(path);
            gtk_label_set_text(GTK_LABEL(w->project), name);
            controls(w, FALSE);
            reset(NULL, w);
        } else {
            append(w, "Navak", "Choose a local project folder.");
        }
        g_object_unref(file);
    } else if (error && !g_error_matches(error, GTK_DIALOG_ERROR, GTK_DIALOG_ERROR_DISMISSED) &&
               !g_error_matches(error, GTK_DIALOG_ERROR, GTK_DIALOG_ERROR_CANCELLED) &&
               !g_error_matches(error, G_IO_ERROR, G_IO_ERROR_CANCELLED)) {
        append(w, "Navak", error->message);
    }
    g_object_unref(dialog);
}

static void choose(GtkWidget *sender, gpointer data) {
    (void)sender;
    Window *w = data;
    GtkFileDialog *dialog = gtk_file_dialog_new();
    gtk_file_dialog_set_title(dialog, "Choose a project");
    gtk_file_dialog_select_folder(dialog, w->window, NULL, selected, w);
}

static void send_message(GtkWidget *sender, gpointer data);

static gboolean receive(gpointer data) {
    Window *w = data;
    int ok = 0;
    char *reply = navak_receive(&ok);
    if (!reply)
        return G_SOURCE_CONTINUE;
    w->timer = 0;
    append(w, ok ? "Codex" : "Navak", reply);
    controls(w, FALSE);
    gtk_widget_grab_focus(w->entry);
    if (w->smoke) {
        const char *expected = w->turns == 0 ? "Navak fixture reply" : "Navak resumed reply";
        GtkTextBuffer *buffer = gtk_text_view_get_buffer(GTK_TEXT_VIEW(w->view));
        GtkTextIter begin, end;
        gtk_text_buffer_get_bounds(buffer, &begin, &end);
        gchar *shown = gtk_text_buffer_get_text(buffer, &begin, &end, FALSE);
        gboolean valid = ok && strcmp(reply, expected) == 0 && strstr(shown, expected) != NULL;
        g_free(shown);
        if (!valid || ++w->turns == 2) {
            w->result = valid ? 0 : 1;
            g_main_loop_quit(w->loop);
        } else {
            gtk_editable_set_text(GTK_EDITABLE(w->entry), "Continue smoke conversation");
            send_message(NULL, w);
        }
    }
    navak_release_text(reply);
    return G_SOURCE_REMOVE;
}

static void send_message(GtkWidget *sender, gpointer data) {
    (void)sender;
    Window *w = data;
    if (w->timer)
        return;
    const char *prompt = gtk_editable_get_text(GTK_EDITABLE(w->entry));
    char *error = navak_compose(w->folder, prompt);
    if (error) {
        append(w, "Navak", error);
        navak_release_text(error);
        if (w->smoke) {
            w->result = 1;
            g_main_loop_quit(w->loop);
        }
        return;
    }
    append(w, "You", prompt);
    gtk_editable_set_text(GTK_EDITABLE(w->entry), "");
    controls(w, TRUE);
    w->timer = g_timeout_add(100, receive, w);
}

static void stop(GtkWidget *sender, gpointer data) {
    (void)sender;
    Window *w = data;
    navak_interrupt();
    if (w->timer) {
        g_source_remove(w->timer);
        w->timer = 0;
    }
    append(w, "Navak", "Turn stopped.");
    controls(w, FALSE);
    gtk_widget_grab_focus(w->entry);
}

static gboolean close_window(GtkWindow *window, gpointer data) {
    (void)window;
    Window *w = data;
    g_main_loop_quit(w->loop);
    return TRUE;
}

static gboolean smoke_start(gpointer data) {
    Window *w = data;
    w->folder = g_strdup(g_getenv("NAVAK_SMOKE_WORKSPACE"));
    gtk_editable_set_text(GTK_EDITABLE(w->entry), "Start smoke conversation");
    send_message(NULL, w);
    return G_SOURCE_REMOVE;
}

static gboolean smoke_timeout(gpointer data) {
    Window *w = data;
    w->smoke_timer = 0;
    w->result = 1;
    g_main_loop_quit(w->loop);
    return G_SOURCE_REMOVE;
}

int navak_window_main(int smoke) {
    g_set_prgname("org.navak.Desktop");
    /* This text window needs no GPU effects. Keep an explicitly selected GTK renderer. */
    g_setenv("GSK_RENDERER", "cairo", FALSE);
    if (!gtk_init_check()) {
        fprintf(stderr, "Navak needs a graphical session.\n");
        return 1;
    }
    Window w = {0};
    w.smoke = smoke;
    w.result = smoke ? 1 : 0;
    w.loop = g_main_loop_new(NULL, FALSE);
    w.window = GTK_WINDOW(gtk_window_new());
    gtk_window_set_title(w.window, "Navak");
    gtk_window_set_icon_name(w.window, "org.navak.Desktop");
    gtk_window_set_default_size(w.window, 740, 520);
    GtkWidget *box = gtk_box_new(GTK_ORIENTATION_VERTICAL, 12);
    gtk_widget_set_margin_start(box, 18);
    gtk_widget_set_margin_end(box, 18);
    gtk_widget_set_margin_top(box, 14);
    gtk_widget_set_margin_bottom(box, 14);
    gtk_window_set_child(w.window, box);
    GtkWidget *header = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 10);
    gtk_box_append(GTK_BOX(box), header);
    w.choose = gtk_button_new_with_mnemonic("_Project…");
    w.project = gtk_label_new("Choose a project to start");
    gtk_widget_set_hexpand(w.project, TRUE);
    gtk_label_set_xalign(GTK_LABEL(w.project), 0);
    gtk_label_set_ellipsize(GTK_LABEL(w.project), PANGO_ELLIPSIZE_MIDDLE);
    w.reset = gtk_button_new_with_mnemonic("_New chat");
    gtk_box_append(GTK_BOX(header), w.choose);
    gtk_box_append(GTK_BOX(header), w.project);
    gtk_box_append(GTK_BOX(header), w.reset);
    GtkWidget *scroll = gtk_scrolled_window_new();
    gtk_widget_set_vexpand(scroll, TRUE);
    gtk_box_append(GTK_BOX(box), scroll);
    w.view = gtk_text_view_new();
    gtk_text_view_set_editable(GTK_TEXT_VIEW(w.view), FALSE);
    gtk_text_view_set_wrap_mode(GTK_TEXT_VIEW(w.view), GTK_WRAP_WORD_CHAR);
    gtk_text_view_set_left_margin(GTK_TEXT_VIEW(w.view), 12);
    gtk_text_view_set_right_margin(GTK_TEXT_VIEW(w.view), 12);
    gtk_text_view_set_top_margin(GTK_TEXT_VIEW(w.view), 10);
    gtk_accessible_update_property(GTK_ACCESSIBLE(w.view), GTK_ACCESSIBLE_PROPERTY_LABEL,
                                   "Conversation", -1);
    gtk_scrolled_window_set_child(GTK_SCROLLED_WINDOW(scroll), w.view);
    GtkWidget *footer = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 8);
    gtk_box_append(GTK_BOX(box), footer);
    w.entry = gtk_entry_new();
    gtk_entry_set_placeholder_text(GTK_ENTRY(w.entry), "Message Codex");
    gtk_accessible_update_property(GTK_ACCESSIBLE(w.entry), GTK_ACCESSIBLE_PROPERTY_LABEL,
                                   "Message Codex", -1);
    gtk_widget_set_hexpand(w.entry, TRUE);
    w.send = gtk_button_new_with_mnemonic("_Send");
    w.stop = gtk_button_new_with_mnemonic("S_top");
    gtk_box_append(GTK_BOX(footer), w.entry);
    gtk_box_append(GTK_BOX(footer), w.send);
    gtk_box_append(GTK_BOX(footer), w.stop);
    controls(&w, FALSE);
    g_signal_connect(w.window, "close-request", G_CALLBACK(close_window), &w);
    g_signal_connect(w.choose, "clicked", G_CALLBACK(choose), &w);
    g_signal_connect(w.reset, "clicked", G_CALLBACK(reset), &w);
    g_signal_connect(w.stop, "clicked", G_CALLBACK(stop), &w);
    g_signal_connect(w.send, "clicked", G_CALLBACK(send_message), &w);
    g_signal_connect(w.entry, "activate", G_CALLBACK(send_message), &w);
    if (smoke) {
        g_idle_add(smoke_start, &w);
        w.smoke_timer = g_timeout_add_seconds(40, smoke_timeout, &w);
    } else
        gtk_window_present(w.window);
    g_main_loop_run(w.loop);
    if (w.smoke_timer)
        g_source_remove(w.smoke_timer);
    if (w.timer)
        g_source_remove(w.timer);
    navak_clear();
    gtk_window_destroy(w.window);
    g_free(w.folder);
    g_main_loop_unref(w.loop);
    if (smoke && w.result == 0)
        puts("NAVAK_DESKTOP_SMOKE_OK");
    return w.result;
}
