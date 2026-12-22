package main

import (
	"bytes"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"reflect"
	"strings"
	"sync"
	"time"

	te "github.com/reyamira/terminal-engine/sdk/go"
)

func require(ok bool, message string) {
	if !ok {
		panic(message)
	}
}
func must[T any](value T, err error) T {
	if err != nil {
		panic(err)
	}
	return value
}
func check(err error) {
	if err != nil {
		panic(err)
	}
}
func key(name string) []byte { return must(hex.DecodeString(os.Getenv(name))) }
func denied(err error) {
	var denial te.RemoteErrorDenied
	require(errors.As(err, &denial), fmt.Sprintf("expected typed permission denial, got %v", err))
}
func closeStatus(status te.RemoteInputStatus) {
	accepted, ok := status.(te.RemoteInputStatusAccepted)
	require(ok, "input was not accepted")
	check(accepted.Receipt.Close())
}
func parity(path string) {
	data := must(os.ReadFile(path))
	check(te.ValidateSchema(data))
	var schema struct {
		Types   map[string]json.RawMessage `json:"types"`
		Methods []struct {
			Owner  *string           `json:"owner"`
			Name   string            `json:"name"`
			Static bool              `json:"static"`
			Args   []json.RawMessage `json:"args"`
			Return string            `json:"return"`
		} `json:"methods"`
	}
	check(json.Unmarshal(data, &schema))
	types, methods := te.APITypes(), te.APIMethods()
	require(len(types) == len(schema.Types), "Go types do not match the SDK schema")
	require(len(methods) == len(schema.Methods), "Go methods do not match the SDK schema")
	for name := range schema.Types {
		require(types[name] != nil, "missing Go type: "+name)
	}
	errorType := reflect.TypeOf((*error)(nil)).Elem()
	for _, method := range schema.Methods {
		name := method.Name
		if method.Owner != nil {
			name = *method.Owner + "." + name
		}
		signature, ok := methods[name]
		require(ok, "missing Go method: "+name)
		inputs := len(method.Args)
		if !method.Static {
			inputs++
		}
		outputs := 2
		if method.Return == "()" {
			outputs = 1
		}
		require(signature.NumIn() == inputs && signature.NumOut() == outputs, "wrong Go signature: "+name)
		require(signature.Out(outputs-1) == errorType, "method does not return errors: "+name)
	}
	require(must(te.NativeBuildInfo()) != "", "missing native build information")
}
func waitText(session *te.Session, text string) te.Observation {
	operation := must(session.WaitText(text, 4000))
	defer operation.Close()
	return must(operation.Result())
}
func local() {
	var lock sync.Mutex
	var raw bytes.Buffer
	received := make(chan struct{}, 1)
	listener := te.EventListenerFunc(func(_ uint64, event te.Event) {
		if output, ok := event.(te.EventOutput); ok {
			lock.Lock()
			raw.Write(output.Bytes)
			lock.Unlock()
			select {
			case received <- struct{}{}:
			default:
			}
		}
	})
	script := "stty -echo; printf 'go-ready\\n'; while IFS= read -r line; do if [ \"$line\" = quit ]; then exit 7; fi; printf 'reply:%s\\n' \"$line\"; done"
	session := must(te.SessionSpawn("/bin/sh", []string{"-c", script}, 80, 24, listener))
	defer session.Close()
	defer session.Shutdown()
	ready := waitText(session, "go-ready")
	require(ready.Alive, "PTY did not stay alive")
	check(session.Resize(93, 31))
	resized := must(session.Observe())
	require(resized.Columns == 93 && resized.Rows == 31, "PTY resize failed")
	line := []byte("go-input-é\n")
	receipt := must(session.Send(line, te.None[te.RevisionGuard]()))
	require(must(receipt.End())-must(receipt.Start()) == uint64(len(line)), "input receipt has wrong byte range")
	require(must(receipt.SessionId()) == ready.SessionId, "receipt belongs to another PTY")
	observed := waitText(session, "reply:go-input-é")
	require(observed.Revision >= ready.Revision, "PTY revision regressed")
	delivery := must(session.InputDelivery(receipt))
	require(delivery.AcceptedBytes >= uint64(len(line)), "input delivery lost bytes")
	check(receipt.Close())
	view := must(session.ObserverView())
	require(must(view.Read("viewport", "plain")) != "", "observer view returned no text")
	{
		observerController := must(view.Controller())
		err := observerController.SetInputOwned(true)
		var rejected te.BindingErrorEngine
		require(errors.As(err, &rejected) && rejected.Category == te.EngineErrorCategoryInvalidInput, "observer-only controller accepted input ownership")
		effect := must(observerController.CommitText("must-not-arrive")).Effect
		ignored, ok := effect.(te.InteractionEffectIgnored)
		require(ok && ignored.Reason == te.IgnoreReasonReadOnly, "observer-only controller did not reject input")
		check(observerController.Close())
	}
	controller := must(session.InteractiveController())
	check(controller.SetInputOwned(true))
	_ = must(controller.Focus(true))
	_ = must(controller.CommitText("go-controller"))
	_ = must(controller.Key(te.KeyInput{Action: te.KeyActionPress, PhysicalKey: te.PhysicalKeyEnter, UnshiftedCodepoint: te.None[uint32]()}))
	waitText(session, "reply:go-controller")
	check(controller.Close())
	check(view.Close())
	pending := must(session.WaitText("never-written-marker", 4000))
	check(pending.Cancel())
	_, err := pending.Result()
	var cancelled te.BindingErrorCancelled
	require(errors.As(err, &cancelled), fmt.Sprintf("wait cancellation lost typed error: %v", err))
	check(pending.Close())
	select {
	case <-received:
	case <-time.After(4 * time.Second):
		panic("native callback never arrived")
	}
	lock.Lock()
	sawOutput := strings.Contains(raw.String(), "go-ready")
	lock.Unlock()
	require(sawOutput, "callback did not preserve native output")
	quit := must(session.Send([]byte("quit\n"), te.None[te.RevisionGuard]()))
	check(quit.Close())
	exited := must(session.WaitExit(4000))
	exit := must(exited.Result())
	check(exited.Close())
	require(!exit.Alive && exit.ExitCode.Present && exit.ExitCode.Value == 7, "PTY exit status was lost")
	check(session.Shutdown())
	fmt.Println("Go installed local PTY and callback proof passed")
}
func remote() {
	options := func(keyName string) te.RemoteOptions {
		return te.RemoteOptions{SecretKey: key(keyName), HostId: os.Getenv("TERMINAL_ENGINE_REMOTE_PROOF_HOST_ID"), DirectAddresses: strings.Split(os.Getenv("TERMINAL_ENGINE_REMOTE_PROOF_ADDRESSES"), "\n"), RelayUrl: te.None[string]()}
	}
	writer := must(te.RemoteClientConnect(options("TERMINAL_ENGINE_REMOTE_PROOF_WRITER_KEY")))
	reader := must(te.RemoteClientConnect(options("TERMINAL_ENGINE_REMOTE_PROOF_OBSERVER_KEY")))
	defer writer.Close()
	defer reader.Close()
	defer writer.Shutdown()
	defer reader.Shutdown()
	sessions := must(writer.ListSessions())
	require(len(sessions) > 0, "remote fixture has no sessions")
	check(writer.Attach(sessions[0]))
	check(reader.Attach(sessions[0]))
	_ = must(reader.Observe())
	denied(reader.Claim())
	_, err := reader.SemanticSnapshot()
	denied(err)
	check(writer.Claim())
	id := must(te.RemoteInputId())
	closeStatus(must(writer.Send(id, []byte("go-remote\n"))))
	observation := must(writer.Observe())
	deadline := time.Now().Add(4 * time.Second)
	for !strings.Contains(observation.Observation.Text, "reply:go-remote") {
		remaining := time.Until(deadline)
		require(remaining > 0, "remote input never reached the PTY")
		observation = must(writer.Watch(uint32(remaining.Milliseconds() + 1)))
	}
	require(observation.Cursor.SessionId == sessions[0], "remote cursor has wrong session")
	closeStatus(must(writer.Receipt(id)))
	semantic := must(writer.SemanticSnapshot())
	require(semantic.Snapshot.Present && semantic.Timeline.Enabled, "remote semantic snapshot unavailable")
	subscription := must(writer.SubscribeSemantic(te.None[te.RemoteSemanticCursor]()))
	initial := must(subscription.Next(4000))
	require(initial.Snapshot.Present, "remote subscription lost initial snapshot")
	check(subscription.Cancel())
	check(subscription.Close())
	check(writer.Release())
	fmt.Println("Go installed remote PTY and permission proof passed")
}
func device() {
	endpoint := must(te.DeviceEndpointFromFile(os.Getenv("TE_DEVICE_ENDPOINT")))
	writerKey := must(te.DeviceAppKeyFromBytes(key("TE_DEVICE_WRITER_KEY")))
	readerKey := must(te.DeviceAppKeyFromBytes(key("TE_DEVICE_READER_KEY")))
	defer writerKey.Close()
	defer readerKey.Close()
	require(bytes.Equal(must(writerKey.ToBytes()), key("TE_DEVICE_WRITER_KEY")), "device application key did not round-trip")
	writer := must(te.DeviceClientConnect(endpoint, writerKey))
	reader := must(te.DeviceClientConnect(endpoint, readerKey))
	defer writer.Close()
	defer reader.Close()
	defer writer.Shutdown()
	defer reader.Shutdown()
	sessions := must(writer.Sessions(os.Getenv("TE_DEVICE_HOST")))
	require(len(sessions) > 0, "device fixture has no sessions")
	session := sessions[0]
	readerSessions := must(reader.Sessions(os.Getenv("TE_DEVICE_HOST")))
	require(len(readerSessions) > 0 && readerSessions[0].SessionId == session.SessionId, "reader cannot list approved sessions")
	_ = must(reader.Sync(session))
	denied(reader.Claim(session))
	check(writer.Claim(session))
	id := must(te.RemoteInputId())
	closeStatus(must(writer.Input(session, id, []byte("go-device-permission\n"))))
	observed := must(writer.Sync(session))
	deadline := time.Now().Add(4 * time.Second)
	for !strings.Contains(observed.Observation.Text, "go-device-permission") {
		remaining := time.Until(deadline)
		require(remaining > 0, "device input never reached the PTY")
		observed = must(writer.Watch(session, uint32(remaining.Milliseconds()+1)))
	}
	require(observed.Cursor.SessionId == session.SessionId, "device cursor has wrong session")
	closeStatus(must(writer.Receipt(session, id)))
	readerView := must(reader.Sync(session))
	require(strings.Contains(readerView.Observation.Text, "go-device-permission"), "reader sync lost device output")
	directory := must(writer.Directory(os.Getenv("TE_DEVICE_HOST")))
	require(directory.HostId == session.HostId && len(directory.Sessions) > 0, "directory lookup lost device session")
	check(writer.Release(session))
	target := must(writer.Target(session))
	require(must(target.Session()) == session, "device target has wrong identity")
	_ = must(target.Sync())
	check(target.Shutdown())
	check(target.Close())
	denied(reader.Claim(session))
	fmt.Println("Go installed device PTY, directory and permission proof passed")
}
func main() {
	require(len(os.Args) == 3, "usage: native-proof local|remote|device SCHEMA")
	parity(os.Args[2])
	switch os.Args[1] {
	case "local":
		local()
	case "remote":
		remote()
	case "device":
		device()
	default:
		panic("unknown proof mode")
	}
}
