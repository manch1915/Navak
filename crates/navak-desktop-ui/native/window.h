#ifndef NAVAK_DESKTOP_WINDOW_H
#define NAVAK_DESKTOP_WINDOW_H
char *navak_compose(const char *folder, const char *message);
char *navak_receive(int *success);
void navak_clear(void);
void navak_interrupt(void);
void navak_release_text(char *value);
int navak_window_main(int smoke);
#endif
