package terminalengine

import (
	"bytes"
	"encoding/binary"
	"errors"
	"reflect"
	"testing"
	"time"
)

func lifetimeSession(t *testing.T) *Session {
	t.Helper()
	session, err := SessionSpawn("/bin/sh", []string{"-c", "cat >/dev/null"}, 80, 24, nil)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := session.Shutdown(); err != nil {
			t.Error(err)
		}
		if err := session.Close(); err != nil {
			t.Error(err)
		}
	})
	return session
}

func closePromptly(t *testing.T, handle *objectHandle) {
	t.Helper()
	done := make(chan error, 1)
	go func() { done <- handle.Close() }()
	select {
	case err := <-done:
		if err != nil {
			t.Fatal(err)
		}
	case <-time.After(time.Second):
		t.Fatal("Close blocked an active call")
	}
}

func expectClosed(t *testing.T, err error) {
	t.Helper()
	var internal *InternalError
	if !errors.As(err, &internal) || internal.Status != 2 {
		t.Fatalf("expected a closed-object error, got %v", err)
	}
}

func TestCloseAllowsCancellationOfBorrowedResult(t *testing.T) {
	session := lifetimeSession(t)
	pending, err := session.WaitText("never-written-lifetime-marker", 4000)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = pending.Close() })

	// Acquire synchronously: Close must run after Result owns its native ID.
	// Scheduling the goroutine is not the synchronization mechanism.
	method := wireMethods["WaitOperation.result"]
	args := []any{pending}
	writer := wireWriter{}
	writer.borrow(args, method)
	done := make(chan error, 1)
	go func() {
		var observation Observation
		err := writer.call("WaitOperation.result", &observation, args, method)
		writer.releaseBorrows()
		done <- err
	}()

	closePromptly(t, pending.objectHandle)
	_, err = pending.Result()
	expectClosed(t, err)
	cancelled := make(chan error, 1)
	go func() { cancelled <- pending.Cancel() }()
	select {
	case err := <-cancelled:
		if err != nil {
			t.Fatal(err)
		}
	case <-time.After(time.Second):
		t.Fatal("Cancel blocked behind Close and Result")
	}
	select {
	case err := <-done:
		var cancelled BindingErrorCancelled
		if !errors.As(err, &cancelled) {
			t.Fatalf("Result lost cancellation: %v", err)
		}
	case <-time.After(time.Second):
		t.Fatal("Result did not complete after cancellation")
	}
	expectClosed(t, pending.Cancel())
	pending.mu.Lock()
	defer pending.mu.Unlock()
	if pending.id != 0 || pending.active != 0 {
		t.Fatal("the last call did not release the closed handle")
	}
}

func TestCloseAllowsShutdownOfBorrowedOwner(t *testing.T) {
	session, err := SessionSpawn("/bin/sh", []string{"-c", "cat >/dev/null"}, 80, 24, nil)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = session.Close() })
	writer := wireWriter{}
	defer func() {
		writer.releaseBorrows()
		_ = session.Shutdown()
	}()
	writer.borrow([]any{session}, wireMethods["Session.observe"])
	closePromptly(t, session.objectHandle)
	if err := session.Shutdown(); err != nil {
		t.Fatal(err)
	}
	writer.releaseBorrows()
	expectClosed(t, session.Shutdown())
}

func TestNestedBorrowsKeepCapturedIDsAndUnwind(t *testing.T) {
	session := lifetimeSession(t)
	first, err := session.Send([]byte("first\n"), None[RevisionGuard]())
	if err != nil {
		t.Fatal(err)
	}
	defer first.Close()
	second, err := session.Send([]byte("second\n"), None[RevisionGuard]())
	if err != nil {
		t.Fatal(err)
	}
	defer second.Close()

	value := Some([]*InputReceipt{first, second, first})
	method := methodSpec{Static: true, Args: []fieldSpec{{Type: "Option<Vec<InputReceipt>>"}}}
	writer := wireWriter{}
	defer writer.releaseBorrows()
	writer.borrow([]any{value}, method)
	first.mu.Lock()
	if first.active != 1 {
		first.mu.Unlock()
		t.Fatal("a repeated nested handle was borrowed more than once")
	}
	first.mu.Unlock()
	firstID, secondID := writer.borrowed[first.objectHandle], writer.borrowed[second.objectHandle]
	closePromptly(t, first.objectHandle)
	closePromptly(t, second.objectHandle)
	writer.write("Option<Vec<InputReceipt>>", reflect.ValueOf(value))
	expected := binary.LittleEndian.AppendUint32([]byte{1}, 3)
	for _, id := range []uint64{firstID, secondID, firstID} {
		expected = binary.LittleEndian.AppendUint64(expected, id)
	}
	if !bytes.Equal(writer.data, expected) {
		t.Fatal("Close changed the IDs captured by a nested borrow")
	}
	writer.releaseBorrows()

	// The first argument succeeds before the closed nested argument fails.
	// Deferred cleanup must undo that partial acquisition exactly once.
	var failure any
	func() {
		partial := wireWriter{}
		defer partial.releaseBorrows()
		defer func() { failure = recover() }()
		partial.borrow([]any{session, Some([]*InputReceipt{first})}, methodSpec{
			Static: true,
			Args: []fieldSpec{{Type: "Session"}, {Type: "Option<Vec<InputReceipt>>"}},
		})
	}()
	if failure == nil {
		t.Fatal("a closed nested handle was accepted")
	}
	session.mu.Lock()
	defer session.mu.Unlock()
	if session.active != 0 {
		t.Fatal("a failed nested borrow retained the preceding handle")
	}
}
