#include "amber_up.h"
#ifndef AMBER_STATIC_LINK
#include "amber_up_dlopen.h"
#endif

#include <iostream>
#include <stdexcept>
#include <vector>

static uint64_t read_word(unsigned size) {
  uint64_t word = 0;
  for (unsigned i = 0; i < size; ++i) {
    int octet = std::cin.get();
    if (octet < 0) throw std::runtime_error("truncated operation");
    word |= uint64_t(octet) << (8 * i);
  }
  return word;
}

static void write_word(uint32_t word) {
  for (unsigned i = 0; i < 4; ++i) std::cout.put(char(word >> (8 * i)));
}

static std::vector<uint8_t> read_bytes(uint32_t size) {
  if (size > 1u << 20) throw std::runtime_error("test buffer exceeds fixture limit");
  std::vector<uint8_t> result(size);
  if (size && !std::cin.read(reinterpret_cast<char *>(result.data()), size)) {
    throw std::runtime_error("truncated buffer");
  }
  return result;
}

template <typename Requirements, typename Init, typename Step, typename Reset>
static void run(Requirements requirements, Init init, Step step, Reset reset) {
  auto layout = requirements();
  auto size = layout & 65535;
  auto alignment = layout >> 16;
  if (!size || alignment != alignof(uint64_t)) throw std::runtime_error("unsupported workspace");
  std::vector<uint64_t> workspace((size + 7) / 8);
  write_word(layout);
  bool ready = false;
  for (int operation; (operation = std::cin.get()) >= 0;) {
    if (operation == 0) {
      auto width = uint32_t(read_word(4));
      auto max_rows = read_word(8);
      auto result = init(workspace.data(), width, max_rows);
      ready = ready || (result & 15) == AMBER_UP_OK;
      write_word(result);
    } else if (ready && operation == 1) {
      auto final_input = uint32_t(read_word(1));
      auto in_len = uint32_t(read_word(4));
      auto out_len = uint32_t(read_word(4));
      auto input = read_bytes(in_len);
      auto output = read_bytes(out_len);
      auto result = step(workspace.data(), input.data(), in_len, output.data(), out_len, final_input);
      write_word(result);
      if (out_len) std::cout.write(reinterpret_cast<const char *>(output.data()), out_len);
    } else if (ready && operation == 2) {
      write_word(reset(workspace.data()));
    } else {
      throw std::runtime_error("unexpected operation or uninitialized workspace");
    }
  }
  if (!std::cout) throw std::runtime_error("trace write failed");
}

int main(int argc, char **argv) {
  try {
#ifdef AMBER_STATIC_LINK
    if (argc != 1) return 2;
    (void)argv;
    run(amber_up_requirements, amber_up_init, amber_up_step, amber_up_reset);
#else
    if (argc != 2) return 2;
    amber_up_api api{};
    if (!amber_up_open(&api, argv[1])) throw std::runtime_error("cannot load Amber Up exports");
    run(api.requirements, api.init, api.step, api.reset);
    dlclose(api.handle);
#endif
  } catch (const std::exception &error) {
    std::cerr << error.what() << '\n';
    return 1;
  }
}
