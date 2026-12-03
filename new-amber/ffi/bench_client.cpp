#include "amber_up_dlopen.h"

#include <array>
#include <chrono>
#include <cstdlib>
#include <cstring>
#include <fcntl.h>
#include <iostream>
#include <stdexcept>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>

class Image {
 public:
  explicit Image(const char *path) {
    const int fd = open(path, O_RDONLY);
    if (fd < 0) throw std::runtime_error("cannot open measured ELF");
    struct stat metadata{};
    if (fstat(fd, &metadata) != 0 || metadata.st_size <= 0) {
      close(fd);
      throw std::runtime_error("cannot measure ELF extent");
    }
    size_ = size_t(metadata.st_size);
    ptr_ = mmap(nullptr, size_, PROT_READ | PROT_EXEC, MAP_PRIVATE, fd, 0);
    close(fd);
    if (ptr_ == MAP_FAILED) throw std::runtime_error("cannot map measured ELF");
  }
  ~Image() { munmap(ptr_, size_); }
  Image(const Image &) = delete;
  Image &operator=(const Image &) = delete;

  template<class T> T entry(const char *offset) const {
    const auto at = std::stoull(offset);
    if (at >= size_) throw std::runtime_error("invalid measured entry offset");
    return reinterpret_cast<T>(static_cast<char *>(ptr_) + at);
  }

 private:
  void *ptr_;
  size_t size_;
};

using Clock = std::chrono::steady_clock;

template<class Callback>
static uint64_t elapsed(Callback callback) {
  const auto start = Clock::now();
  callback();
  return std::chrono::duration_cast<std::chrono::nanoseconds>(Clock::now() - start).count();
}

static void report(const char *kind, unsigned width, unsigned count, uint64_t ns, unsigned check) {
  std::cout << kind << ',' << width << ',' << count << ',' << ns << ',' << check << '\n';
}

int main(int argc, char **argv) {
  if (argc != 9) return 2;
  try {
    const Image scalar(argv[1]), simd(argv[4]);
    using Init = decltype(&amber_up_init);
    using Step = decltype(&amber_up_step);
    const auto scalar_init = scalar.entry<Init>(argv[2]);
    const auto scalar_step = scalar.entry<Step>(argv[3]);
    const auto simd_init = simd.entry<Init>(argv[5]);
    const auto simd_step = simd.entry<Step>(argv[6]);
    amber_up_api shared{};
    if (!amber_up_open(&shared, argv[7])) throw std::runtime_error("cannot load measured shared object");
    const auto n = unsigned(std::stoul(argv[8]));
    const auto req = shared.requirements;
    if (req() != (8u << 16 | 88u)) throw std::runtime_error("unexpected workspace ABI");

    unsigned calls = 0;
    auto time = elapsed([&] {
      for (unsigned i = 0; i < n; ++i) calls += req();
    });
    report("shared-requirements", 0, n, time, calls);

    for (unsigned width : {1, 15, 16, 17, 64}) {
      std::array<uint8_t, 64> input{}, scalar_output{}, simd_output{}, reference{};
      alignas(8) std::array<uint8_t, 88> a{}, b{};
      for (unsigned i = 0; i < width; ++i) input[i] = uint8_t(241 + 13 * i);
      if (scalar_init(a.data(), width, n) || simd_init(b.data(), width, n)) return 3;
      const auto result = width << 16 | width << 8 | AMBER_UP_NEED_INPUT;
      unsigned observed = 0;
      time = elapsed([&] {
        for (unsigned i = 0; i < n; ++i) {
          if (scalar_step(a.data(), input.data(), width, scalar_output.data(), width, 0) != result)
            throw std::runtime_error("scalar benchmark ABI result differs");
          observed += scalar_output[i % width];
        }
      });
      const unsigned want = observed;
      report("scalar-step", width, n, time, observed);
      observed = 0;
      time = elapsed([&] {
        for (unsigned i = 0; i < n; ++i) {
          if (simd_step(b.data(), input.data(), width, simd_output.data(), width, 0) != result)
            throw std::runtime_error("SIMD benchmark ABI result differs");
          observed += simd_output[i % width];
        }
      });
      report("sse2-step", width, n, time, observed);
      if (observed != want || simd_output != scalar_output) return 4;
      observed = 0;
      time = elapsed([&] {
        for (unsigned row = 0; row < n; ++row) {
          for (unsigned col = 0; col < width; ++col) reference[col] += input[col];
          observed += reference[row % width];
        }
      });
      report("reference-loop", width, n, time, observed);
      if (observed != want || scalar_output != reference) return 5;
    }
    dlclose(shared.handle);
  } catch (const std::exception &e) {
    std::cerr << e.what() << '\n';
    return 1;
  }
}
