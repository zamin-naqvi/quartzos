/* chello: a QuartzOS program written in C.
 *   chello [args...]   prints its arguments, uses the heap and the
 *                      filesystem, and exits with the number of arguments. */
#include <qlibc.h>

static int cmp_int(const void *a, const void *b) { return *(const int *)a - *(const int *)b; }

static void sort(int *v, int n) {
    for (int i = 1; i < n; i++)
        for (int j = i; j > 0 && cmp_int(&v[j - 1], &v[j]) > 0; j--) {
            int t = v[j]; v[j] = v[j - 1]; v[j - 1] = t;
        }
}

int main(int argc, char **argv) {
    q_sysinfo si;
    q_sys_info(&si);
    printf("hello from C: pid %lu, ABI v%u, %u cores\n", q_getpid(), si.abi_version, si.cores);
    for (int i = 0; i < argc; i++) printf("  argv[%d] = %s\n", i, argv[i]);

    int *v = (int *)malloc(1000 * sizeof(int));
    for (int i = 0; i < 1000; i++) v[i] = (i * 7919) % 1000;
    sort(v, 1000);
    int ok = 1;
    for (int i = 0; i < 1000; i++) ok &= v[i] == i;
    free(v);
    printf("heap + sort: %s\n", ok ? "ok" : "FAILED");

    const char *msg = "written by a C program\n";
    const char *path = "home/chello-test.txt";
    if (write_file(path, msg, strlen(msg)) == 0) {
        size_t n;
        char *back = (char *)read_file(path, &n);
        int same = back && strcmp(back, msg) == 0;
        free(back);
        int gone = remove_file(path) == 0 && read_file(path, &n) == NULL;
        printf("file round trip: %s", same && gone ? "ok\n" : "FAILED\n");
    }
    return argc - 1;
}
