// cxxdemo: a QuartzOS program written in C++ (classes, virtual dispatch,
// templates, lambdas, RAII, global constructors) on the freestanding runtime.
#include <qlibc.h>

template <typename T>
class Vec {
  public:
    Vec() = default;
    ~Vec() { delete[] data_; }
    Vec(const Vec &) = delete;
    Vec &operator=(const Vec &) = delete;
    void push(const T &v) {
        if (len_ == cap_) grow();
        data_[len_++] = v;
    }
    size_t size() const { return len_; }
    T &operator[](size_t i) { return data_[i]; }
    template <typename F> void for_each(F f) {
        for (size_t i = 0; i < len_; i++) f(data_[i]);
    }

  private:
    void grow() {
        size_t nc = cap_ ? cap_ * 2 : 4;
        T *n = new T[nc];
        for (size_t i = 0; i < len_; i++) n[i] = data_[i];
        delete[] data_;
        data_ = n;
        cap_ = nc;
    }
    T *data_ = nullptr;
    size_t len_ = 0, cap_ = 0;
};

struct Shape {
    virtual ~Shape() = default;
    virtual long area() const = 0;
    virtual const char *name() const = 0;
};
struct Rect : Shape {
    long w, h;
    Rect(long w, long h) : w(w), h(h) {}
    long area() const override { return w * h; }
    const char *name() const override { return "rect"; }
};
struct Square : Rect {
    explicit Square(long s) : Rect(s, s) {}
    const char *name() const override { return "square"; }
};

static int constructed = 0;
struct Global {
    Global() { constructed = 42; }
};
static Global g_global;

int main(int argc, char **argv) {
    (void)argc;
    (void)argv;
    printf("hello from C++: global constructor ran: %s\n", constructed == 42 ? "yes" : "NO");
    Vec<Shape *> shapes;
    for (long i = 1; i <= 4; i++) shapes.push(i % 2 ? static_cast<Shape *>(new Rect(i, i + 1)) : new Square(i));
    long total = 0;
    shapes.for_each([&](Shape *s) {
        printf("  %-6s area %ld\n", s->name(), s->area());
        total += s->area();
    });
    shapes.for_each([](Shape *s) { delete s; });
    printf("total area %ld (expected 34)\n", total);
    return total == 34 ? 0 : 1;
}
