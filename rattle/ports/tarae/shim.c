// What Rattle can't say on macOS: C's variadic functions, whose arguments arm64 passes on the stack, and a signal handler.
#include <fcntl.h>
#include <signal.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <unistd.h>
int tarae_fcntl_get(int fd, int command) { return fcntl(fd, command); }
int tarae_fcntl_set(int fd, int command, int value) { return fcntl(fd, command, value); }
int tarae_ioctl_int(int fd, unsigned long request, int value) { return ioctl(fd, request, value); }
int tarae_ioctl_winsize(int fd, unsigned long request, void *size) { return ioctl(fd, request, size); }
int tarae_shm_open(const char *name, int flags, unsigned mode) { return shm_open(name, flags, mode); }
static int pipe_end = -1;
static void on_signal(int signal) {
  char byte = signal == SIGCHLD ? 'c' : 't';
  (void)!write(pipe_end, &byte, 1);
}
void tarae_signals_to(int fd) {
  struct sigaction action = {.sa_handler = on_signal, .sa_flags = SA_RESTART | SA_NOCLDSTOP};
  pipe_end = fd;
  sigemptyset(&action.sa_mask);
  sigaction(SIGCHLD, &action, 0);
  sigaction(SIGTERM, &action, 0);
}
