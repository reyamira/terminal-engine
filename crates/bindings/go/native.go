package terminalengine

/*
#cgo CFLAGS: -I${SRCDIR}/include
#cgo LDFLAGS: -L${SRCDIR}/lib -lterminal_engine_interop
#include <stdlib.h>
#include "bridge.h"
*/
import "C"

import (
	"encoding/json"
	"fmt"
	"log"
	"reflect"
	"runtime"
	"runtime/cgo"
	"sync"
	"unsafe"
)

// EventListener runs on the native owner thread. Do not block or re-enter it.
// Event values own their data and can be retained after OnEvent returns.
// Listener panics are logged and do not unwind into the native owner.
// Raw output can contain secrets.
type EventListener interface {
	OnEvent(sequence uint64, event Event)
}
type EventListenerFunc func(uint64, Event)

func (f EventListenerFunc) OnEvent(sequence uint64, event Event) { f(sequence, event) }

type InternalError struct {
	Status uint32
	Detail string
}

func (e *InternalError) Error() string {
	return fmt.Sprintf("terminal engine ABI status %d: %s", e.Status, e.Detail)
}

type objectHandle struct {
	mu     sync.Mutex
	id     uint64
	active uint64
	closed bool
}

func (h *objectHandle) nativeHandle() *objectHandle { return h }

// Close prevents new calls and releases the handle after its active calls finish.
// Cancel and Shutdown remain available while a call is active after Close.
// Call Shutdown first when deterministic owner termination is required.
func (h *objectHandle) Close() error {
	if h == nil {
		return nil
	}
	h.mu.Lock()
	if h.closed {
		h.mu.Unlock()
		return nil
	}
	h.closed = true
	var id uint64
	if h.active == 0 {
		id, h.id = h.id, 0
	}
	h.mu.Unlock()
	runtime.SetFinalizer(h, nil)
	return releaseObject(id)
}

func releaseObject(id uint64) error {
	if id == 0 {
		return nil
	}
	if status := uint32(C.te_sdk_release(C.uint64_t(id))); status != 0 {
		return &InternalError{status, "object release failed"}
	}
	return nil
}

func (h *objectHandle) acquire(control bool) uint64 {
	h.mu.Lock()
	defer h.mu.Unlock()
	if h.id == 0 || (h.closed && !control) {
		wireFailure("closed SDK object")
	}
	h.active++
	return h.id
}

func (h *objectHandle) releaseBorrow() {
	h.mu.Lock()
	h.active--
	var id uint64
	if h.closed && h.active == 0 {
		id, h.id = h.id, 0
	}
	h.mu.Unlock()
	if err := releaseObject(id); err != nil {
		log.Printf("terminal engine: %v", err)
	}
}
func newObjectHandle(id uint64) *objectHandle {
	if id == 0 {
		panic(&InternalError{2, "null SDK object handle"})
	}
	h := &objectHandle{id: id}
	runtime.SetFinalizer(h, func(h *objectHandle) { _ = h.Close() })
	return h
}

type fieldSpec struct {
	Name string `json:"name"`
	Type string `json:"type"`
}
type variantSpec struct {
	Name   string      `json:"name"`
	Fields []fieldSpec `json:"fields"`
}
type typeSpec struct {
	Kind     string        `json:"kind"`
	Fields   []fieldSpec   `json:"fields"`
	Variants []variantSpec `json:"variants"`
}
type methodSpec struct {
	Owner  *string     `json:"owner"`
	Name   string      `json:"name"`
	Static bool        `json:"static"`
	Args   []fieldSpec `json:"args"`
	Return string      `json:"return"`
	Error  *string     `json:"error"`
}
type sdkSchema struct {
	Features []string                   `json:"features"`
	Types    map[string]json.RawMessage `json:"types"`
	Methods  []json.RawMessage          `json:"methods"`
}

var initialization sync.Once
var initializationError error
var wireTypes map[string]typeSpec
var wireMethods map[string]methodSpec

func methodName(m methodSpec) string {
	if m.Owner != nil {
		return *m.Owner + "." + m.Name
	}
	return m.Name
}

// ValidateSchema checks every generated declaration and required feature.
// Compatible libraries can add declarations, but cannot change existing layouts.
func ValidateSchema(data []byte) error {
	var required, available sdkSchema
	if err := json.Unmarshal([]byte(generatedSchema), &required); err != nil {
		return err
	}
	if err := json.Unmarshal(data, &available); err != nil {
		return err
	}
	features := map[string]bool{}
	for _, feature := range available.Features {
		features[feature] = true
	}
	for _, feature := range required.Features {
		if !features[feature] {
			return fmt.Errorf("missing SDK feature %s", feature)
		}
	}
	equal := func(a, b json.RawMessage) bool {
		var left, right any
		return json.Unmarshal(a, &left) == nil && json.Unmarshal(b, &right) == nil && reflect.DeepEqual(left, right)
	}
	for name, definition := range required.Types {
		if !equal(definition, available.Types[name]) {
			return fmt.Errorf("SDK type mismatch: %s", name)
		}
	}
	methods := map[string]json.RawMessage{}
	for _, raw := range available.Methods {
		var m methodSpec
		if err := json.Unmarshal(raw, &m); err != nil {
			return err
		}
		key := methodName(m)
		if _, duplicate := methods[key]; duplicate {
			return fmt.Errorf("duplicate SDK method %s", key)
		}
		methods[key] = raw
	}
	for _, raw := range required.Methods {
		var m methodSpec
		if err := json.Unmarshal(raw, &m); err != nil {
			return err
		}
		if !equal(raw, methods[methodName(m)]) {
			return fmt.Errorf("SDK method mismatch: %s", methodName(m))
		}
	}
	return nil
}

func initialize() error {
	initialization.Do(func() {
		version := uint32(C.te_interop_abi_version())
		if version>>16 != 1 || version < 0x00010002 {
			initializationError = fmt.Errorf("Terminal Engine SDK requires ABI 1.2 or newer in family 1: %#x", version)
			return
		}
		var out C.te_interop_buffer
		status := uint32(C.te_sdk_schema(&out))
		defer C.te_interop_buffer_free(out)
		data := bufferBytes(out)
		if status != 0 {
			initializationError = &InternalError{status, string(data)}
			return
		}
		if initializationError = ValidateSchema(data); initializationError != nil {
			return
		}
		var schema sdkSchema
		initializationError = json.Unmarshal([]byte(generatedSchema), &schema)
		if initializationError != nil {
			return
		}
		wireTypes = make(map[string]typeSpec, len(schema.Types))
		for name, raw := range schema.Types {
			var spec typeSpec
			if initializationError = json.Unmarshal(raw, &spec); initializationError != nil {
				return
			}
			wireTypes[name] = spec
		}
		wireMethods = make(map[string]methodSpec, len(schema.Methods))
		for _, raw := range schema.Methods {
			var method methodSpec
			if initializationError = json.Unmarshal(raw, &method); initializationError != nil {
				return
			}
			wireMethods[methodName(method)] = method
		}
	})
	return initializationError
}

func bufferBytes(out C.te_interop_buffer) []byte {
	if uint64(out.len) > uint64(^uint(0)>>1) {
		panic(&InternalError{2, "SDK buffer exceeds address space"})
	}
	return unsafe.Slice((*byte)(unsafe.Pointer(out.data)), int(out.len))
}

func invoke(name string, result any, args []any) (err error) {
	defer func() {
		if caught := recover(); caught != nil {
			if e, ok := caught.(error); ok {
				err = e
			} else {
				err = fmt.Errorf("SDK encoding: %v", caught)
			}
		}
	}()
	if err = initialize(); err != nil {
		return err
	}
	method, ok := wireMethods[name]
	if !ok {
		return fmt.Errorf("unknown SDK method %s", name)
	}
	writer := wireWriter{}
	defer writer.releaseBorrows()
	writer.borrow(args, method)
	return writer.call(name, result, args, method)
}

// call uses the captured IDs, so Close cannot invalidate an active invocation.
func (writer *wireWriter) call(name string, result any, args []any, method methodSpec) (err error) {
	index := 0
	if !method.Static {
		writer.write(*method.Owner, reflect.ValueOf(args[index]))
		index++
	}
	var listener EventListener
	for _, arg := range method.Args {
		value := args[index]
		index++
		if arg.Type == "Option<EventListener>" {
			if value != nil {
				listener = value.(EventListener)
			}
		} else {
			writer.write(arg.Type, reflect.ValueOf(value))
		}
	}
	cName := C.CString(name)
	defer C.free(unsafe.Pointer(cName))
	var data *C.uint8_t
	if len(writer.data) != 0 {
		data = (*C.uint8_t)(unsafe.Pointer(&writer.data[0]))
	}
	var context C.uint64_t
	if listener != nil {
		context = C.uint64_t(cgo.NewHandle(listener))
	}
	// Native owns context on entry, even when the call fails.
	var out C.te_interop_buffer
	status := uint32(C.te_go_call(cName, data, C.size_t(len(writer.data)), context, &out))
	defer C.te_interop_buffer_free(out)
	runtime.KeepAlive(writer)
	payload := bufferBytes(out)
	if status == 0 {
		if result == nil {
			if len(payload) != 0 {
				return &InternalError{2, "unexpected unit result bytes"}
			}
			return nil
		}
		return decode(method.Return, payload, reflect.ValueOf(result).Elem())
	}
	if status == 1 && method.Error != nil {
		// Both generated error interfaces implement the standard error contract.
		var typed error
		if err = decode(*method.Error, payload, reflect.ValueOf(&typed).Elem()); err != nil {
			return err
		}
		return typed
	}
	return &InternalError{status, name + ": " + string(payload)}
}

//export goTerminalEvent
func goTerminalEvent(context C.uint64_t, sequence C.uint64_t, event *C.uint8_t, length C.size_t) {
	defer func() {
		if caught := recover(); caught != nil {
			log.Printf("Terminal Engine listener failure: %v", caught)
		}
	}()
	handle := cgo.Handle(context)
	if event == nil {
		handle.Delete()
		return
	}
	var decoded Event
	if uint64(length) > uint64(^uint(0)>>1) {
		panic("SDK event exceeds address space")
	}
	data := unsafe.Slice((*byte)(unsafe.Pointer(event)), int(length))
	if err := decode("Event", data, reflect.ValueOf(&decoded).Elem()); err != nil {
		panic(err)
	}
	handle.Value().(EventListener).OnEvent(uint64(sequence), decoded)
}
