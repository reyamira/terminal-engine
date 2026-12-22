package terminalengine

import (
	"encoding/binary"
	"fmt"
	"math"
	"reflect"
	"strings"
	"unicode/utf8"
)

func exported(name string) string {
	var out strings.Builder
	for _, part := range strings.Split(name, "_") {
		if part != "" {
			out.WriteString(strings.ToUpper(part[:1]))
			out.WriteString(part[1:])
		}
	}
	return out.String()
}
func wireFailure(message string) { panic(&InternalError{2, message}) }

type nativeObject interface{ nativeHandle() *objectHandle }
type wireWriter struct {
	data     []byte
	borrowed map[*objectHandle]uint64
}

// Each handle is borrowed once, including handles nested in options and records.
// No mutex spans another borrow, a native call, or an owner-thread callback.
func (w *wireWriter) borrow(args []any, method methodSpec) {
	w.borrowed = map[*objectHandle]uint64{}
	var control *objectHandle
	if !method.Static && (method.Name == "cancel" || method.Name == "shutdown") {
		if object, ok := args[0].(nativeObject); ok {
			value := reflect.ValueOf(object)
			if !value.IsNil() {
				control = object.nativeHandle()
			}
		}
	}
	var collect func(reflect.Value)
	collect = func(value reflect.Value) {
		if !value.IsValid() {
			return
		}
		if value.CanInterface() {
			if object, ok := value.Interface().(nativeObject); ok {
				if value.IsNil() {
					wireFailure("nil SDK object")
				}
				handle := object.nativeHandle()
				if handle == nil {
					wireFailure("uninitialized SDK object")
				}
				if _, borrowed := w.borrowed[handle]; !borrowed {
					w.borrowed[handle] = handle.acquire(handle == control)
				}
				return
			}
		}
		switch value.Kind() {
		case reflect.Interface, reflect.Pointer:
			if !value.IsNil() {
				collect(value.Elem())
			}
		case reflect.Struct:
			if present := value.FieldByName("Present"); present.IsValid() && present.Kind() == reflect.Bool && !present.Bool() {
				return
			}
			for i := range value.NumField() {
				collect(value.Field(i))
			}
		case reflect.Slice, reflect.Array:
			if value.Type().Elem().Kind() == reflect.Uint8 {
				return
			}
			for i := range value.Len() {
				collect(value.Index(i))
			}
		}
	}
	index := 0
	if !method.Static {
		collect(reflect.ValueOf(args[0]))
		index++
	}
	for _, arg := range method.Args {
		if arg.Type != "Option<EventListener>" {
			collect(reflect.ValueOf(args[index]))
		}
		index++
	}
}
func (w *wireWriter) releaseBorrows() {
	for owner := range w.borrowed {
		delete(w.borrowed, owner)
		owner.releaseBorrow()
	}
}
func (w *wireWriter) count(length int) {
	if uint64(length) > math.MaxUint32 {
		wireFailure("SDK collection exceeds u32 length")
	}
	w.data = binary.LittleEndian.AppendUint32(w.data, uint32(length))
}
func (w *wireWriter) write(name string, value reflect.Value) {
	switch name {
	case "u8", "u16", "u32", "u64":
		n := value.Uint()
		switch name {
		case "u8":
			w.data = append(w.data, byte(n))
		case "u16":
			w.data = binary.LittleEndian.AppendUint16(w.data, uint16(n))
		case "u32":
			w.data = binary.LittleEndian.AppendUint32(w.data, uint32(n))
		case "u64":
			w.data = binary.LittleEndian.AppendUint64(w.data, n)
		}
		return
	case "i8", "i16", "i32", "i64":
		n := uint64(value.Int())
		switch name {
		case "i8":
			w.data = append(w.data, byte(n))
		case "i16":
			w.data = binary.LittleEndian.AppendUint16(w.data, uint16(n))
		case "i32":
			w.data = binary.LittleEndian.AppendUint32(w.data, uint32(n))
		case "i64":
			w.data = binary.LittleEndian.AppendUint64(w.data, n)
		}
		return
	case "f32":
		w.data = binary.LittleEndian.AppendUint32(w.data, math.Float32bits(float32(value.Float())))
		return
	case "f64":
		w.data = binary.LittleEndian.AppendUint64(w.data, math.Float64bits(value.Float()))
		return
	case "bool":
		if value.Bool() {
			w.data = append(w.data, 1)
		} else {
			w.data = append(w.data, 0)
		}
		return
	case "String":
		text := value.String()
		if !utf8.ValidString(text) {
			wireFailure("invalid UTF-8 string")
		}
		w.count(len(text))
		w.data = append(w.data, text...)
		return
	case "HashMap<String,String>":
		w.count(value.Len())
		iterator := value.MapRange()
		for iterator.Next() {
			w.write("String", iterator.Key())
			w.write("String", iterator.Value())
		}
		return
	}
	if strings.HasPrefix(name, "Option<") {
		present := value.FieldByName("Present").Bool()
		if present {
			w.data = append(w.data, 1)
			w.write(name[7:len(name)-1], value.FieldByName("Value"))
		} else {
			w.data = append(w.data, 0)
		}
		return
	}
	if strings.HasPrefix(name, "Vec<") {
		w.count(value.Len())
		if name == "Vec<u8>" {
			w.data = append(w.data, value.Bytes()...)
			return
		}
		for i := range value.Len() {
			w.write(name[4:len(name)-1], value.Index(i))
		}
		return
	}
	spec, ok := wireTypes[name]
	if !ok {
		wireFailure("unknown wire type " + name)
	}
	if spec.Kind == "object" {
		handle := value.Interface().(nativeObject).nativeHandle()
		id, borrowed := w.borrowed[handle]
		if !borrowed {
			wireFailure("SDK object is not borrowed")
		}
		w.data = binary.LittleEndian.AppendUint64(w.data, id)
		return
	}
	fields := spec.Fields
	if spec.Kind == "enum" || spec.Kind == "error" {
		var tag uint32
		if value.Kind() == reflect.Interface {
			value = value.Elem()
		}
		if value.Kind() == reflect.Uint32 {
			tag = uint32(value.Uint())
			if uint64(tag) >= uint64(len(spec.Variants)) {
				wireFailure("invalid " + name + " variant")
			}
		} else {
			found := false
			for i, variant := range spec.Variants {
				if variantTypes[name+"."+variant.Name] == value.Type() {
					tag = uint32(i)
					found = true
					break
				}
			}
			if !found {
				wireFailure("invalid " + name + " variant")
			}
		}
		w.data = binary.LittleEndian.AppendUint32(w.data, tag)
		fields = spec.Variants[tag].Fields
	}
	for _, field := range fields {
		w.write(field.Type, value.FieldByName(exported(field.Name)))
	}
}

type wireReader struct {
	data  []byte
	pos   int
	owned []*objectHandle
}

func (r *wireReader) take(size int) []byte {
	if size < 0 || size > len(r.data)-r.pos {
		wireFailure("truncated SDK value")
	}
	value := r.data[r.pos : r.pos+size]
	r.pos += size
	return value
}
func (r *wireReader) count() int { return int(binary.LittleEndian.Uint32(r.take(4))) }
func (r *wireReader) boolean() bool {
	tag := r.take(1)[0]
	if tag > 1 {
		wireFailure("invalid SDK boolean")
	}
	return tag == 1
}
func (r *wireReader) read(name string, target reflect.Value) {
	switch name {
	case "u8":
		target.SetUint(uint64(r.take(1)[0]))
		return
	case "u16":
		target.SetUint(uint64(binary.LittleEndian.Uint16(r.take(2))))
		return
	case "u32":
		target.SetUint(uint64(binary.LittleEndian.Uint32(r.take(4))))
		return
	case "u64":
		target.SetUint(binary.LittleEndian.Uint64(r.take(8)))
		return
	case "i8":
		target.SetInt(int64(int8(r.take(1)[0])))
		return
	case "i16":
		target.SetInt(int64(int16(binary.LittleEndian.Uint16(r.take(2)))))
		return
	case "i32":
		target.SetInt(int64(int32(binary.LittleEndian.Uint32(r.take(4)))))
		return
	case "i64":
		target.SetInt(int64(binary.LittleEndian.Uint64(r.take(8))))
		return
	case "f32":
		target.SetFloat(float64(math.Float32frombits(binary.LittleEndian.Uint32(r.take(4)))))
		return
	case "f64":
		target.SetFloat(math.Float64frombits(binary.LittleEndian.Uint64(r.take(8))))
		return
	case "bool":
		target.SetBool(r.boolean())
		return
	case "String":
		bytes := r.take(r.count())
		if !utf8.Valid(bytes) {
			wireFailure("invalid SDK UTF-8")
		}
		target.SetString(string(bytes))
		return
	case "HashMap<String,String>":
		count := r.count()
		if count > (len(r.data)-r.pos)/8 {
			wireFailure("truncated SDK map")
		}
		value := reflect.MakeMapWithSize(target.Type(), count)
		for range count {
			var key, item string
			r.read("String", reflect.ValueOf(&key).Elem())
			r.read("String", reflect.ValueOf(&item).Elem())
			value.SetMapIndex(reflect.ValueOf(key), reflect.ValueOf(item))
		}
		target.Set(value)
		return
	}
	if strings.HasPrefix(name, "Option<") {
		present := r.boolean()
		target.FieldByName("Present").SetBool(present)
		if present {
			r.read(name[7:len(name)-1], target.FieldByName("Value"))
		}
		return
	}
	if strings.HasPrefix(name, "Vec<") {
		count := r.count()
		if count > len(r.data)-r.pos {
			wireFailure("truncated SDK vector")
		}
		if name == "Vec<u8>" {
			target.SetBytes(append([]byte{}, r.take(count)...))
			return
		}
		value := reflect.MakeSlice(target.Type(), count, count)
		for i := range count {
			r.read(name[4:len(name)-1], value.Index(i))
		}
		target.Set(value)
		return
	}
	spec, ok := wireTypes[name]
	if !ok {
		wireFailure("unknown wire type " + name)
	}
	if spec.Kind == "object" {
		handle := newObjectHandle(binary.LittleEndian.Uint64(r.take(8)))
		r.owned = append(r.owned, handle)
		target.Set(reflect.ValueOf(objectFactories[name](handle)))
		return
	}
	fields := spec.Fields
	destination := target
	if spec.Kind == "enum" || spec.Kind == "error" {
		tag := r.count()
		if tag >= len(spec.Variants) {
			wireFailure("invalid " + name + " variant")
		}
		variant := spec.Variants[tag]
		fields = variant.Fields
		if target.Kind() == reflect.Uint32 {
			target.SetUint(uint64(tag))
			return
		}
		typ, ok := variantTypes[name+"."+variant.Name]
		if !ok {
			wireFailure("missing generated variant " + name + "." + variant.Name)
		}
		destination = reflect.New(typ).Elem()
	}
	for _, field := range fields {
		r.read(field.Type, destination.FieldByName(exported(field.Name)))
	}
	if destination != target {
		target.Set(destination)
	}
}
func decode(name string, data []byte, target reflect.Value) (err error) {
	reader := wireReader{data: data}
	defer func() {
		if caught := recover(); caught != nil {
			if failure, ok := caught.(error); ok {
				err = failure
			} else {
				err = fmt.Errorf("SDK decoding: %v", caught)
			}
		}
		if err != nil {
			for _, owner := range reader.owned {
				_ = owner.Close()
			}
		}
	}()
	reader.read(name, target)
	if reader.pos != len(data) {
		return &InternalError{2, "trailing SDK result bytes"}
	}
	return nil
}
