package main

/*
#cgo LDFLAGS: -ldl
#include "../amber_up_dlopen.h"
#include <stdlib.h>

static uint32_t fw_requirements(amber_up_api *api) { return api->requirements(); }
static uint32_t fw_init(amber_up_api *api, void *ws, uint32_t w, uint64_t rows) {
  return api->init(ws, w, rows);
}
static uint32_t fw_step(amber_up_api *api, void *ws, const uint8_t *i, uint32_t ni, uint8_t *o, uint32_t no, uint32_t final) {
  return api->step(ws, i, ni, o, no, final);
}
static uint32_t fw_reset(amber_up_api *api, void *ws) { return api->reset(ws); }
*/
import "C"

import (
	"bufio"
	"encoding/binary"
	"fmt"
	"io"
	"os"
	"runtime"
	"unsafe"
)

func checked(err error) {
	if err != nil {
		panic(err)
	}
}

func ptr(data []byte) *C.uint8_t {
	return (*C.uint8_t)(unsafe.Pointer(unsafe.SliceData(data)))
}

func run(path string) {
	file := C.CString(path)
	defer C.free(unsafe.Pointer(file))
	var api C.amber_up_api
	if C.amber_up_open(&api, file) == 0 {
		panic("cannot load Amber Up exports")
	}
	defer C.dlclose(api.handle)

	layout := uint32(C.fw_requirements(&api))
	size, alignment := layout&65535, layout>>16
	if size == 0 || alignment != 8 {
		panic("unsupported workspace")
	}
	workspace := C.malloc(C.size_t(size))
	if workspace == nil {
		panic("workspace allocation failed")
	}
	defer C.free(workspace)

	input, output := bufio.NewReader(os.Stdin), bufio.NewWriter(os.Stdout)
	read := func(value any) { checked(binary.Read(input, binary.LittleEndian, value)) }
	emit := func(value uint32) { checked(binary.Write(output, binary.LittleEndian, value)) }
	buffer := func(size uint32) []byte {
		if size > 1<<20 {
			panic("test buffer exceeds fixture limit")
		}
		if size == 0 {
			return nil
		}
		bytes := make([]byte, size)
		_, err := io.ReadFull(input, bytes)
		checked(err)
		return bytes
	}
	emit(layout)
	ready := false
	for {
		op, err := input.ReadByte()
		if err == io.EOF {
			break
		}
		checked(err)
		switch {
		case op == 0:
			var width uint32
			var maxRows uint64
			read(&width)
			read(&maxRows)
			result := uint32(C.fw_init(&api, workspace, C.uint32_t(width), C.uint64_t(maxRows)))
			ready = ready || result&15 == C.AMBER_UP_OK
			emit(result)
		case ready && op == 1:
			var final uint8
			var inLen, outLen uint32
			read(&final)
			read(&inLen)
			read(&outLen)
			src, dst := buffer(inLen), buffer(outLen)
			result := C.fw_step(&api, workspace, ptr(src), C.uint32_t(inLen), ptr(dst), C.uint32_t(outLen), C.uint32_t(final))
			runtime.KeepAlive(src)
			runtime.KeepAlive(dst)
			emit(uint32(result))
			_, err = output.Write(dst)
			checked(err)
		case ready && op == 2:
			emit(uint32(C.fw_reset(&api, workspace)))
		default:
			panic("unexpected operation or uninitialized workspace")
		}
	}
	checked(output.Flush())
}

func main() {
	if len(os.Args) != 2 {
		fmt.Fprintln(os.Stderr, "usage: amber-up-go LIBRARY")
		os.Exit(2)
	}
	run(os.Args[1])
}
